//! The kill drills against a broker (Doc 13, 13.7; Stage 5, B26): the process ends at each of the three crash points,
//! a new process recovers from the outbox and the broker, and no entry is sent twice and no fill is applied twice.
//!
//! The test runs itself again as a child process, which aborts at its crash point. The outbox and the broker keep
//! what they were told in files in a temporary folder, so they outlive the child, as SQL Server and IBKR would.
//! In a build with the `fault-injection` feature the child uses the feature's own [`execution::fault::AbortAt`],
//! read from `TRADING_FAULT`; otherwise a hook of this file that aborts the same way.
use domain::{
    AccountId, IntentId, OrderIntent, OrderSpec, OrderType, Paper, Purpose, RiskDecisionId, Symbol,
    TimeInForce,
};
use execution::fault::{FaultPoint, Faults, NoFaults};
use execution::{AccountActor, IntentState, Outbox, OutboxError, PlaceError, Recovery, Saved};
use ports::{
    AdapterError, BrokerEvent, BrokerOrder, BrokerStatus, Execution, ExecutionAdapter, SubmitAck,
};
use rust_decimal::Decimal;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use tokio::sync::mpsc;

const ACCOUNT: AccountId<Paper> = AccountId::from_u128(1);

/// How a process ended by `std::process::abort()` exits on Windows (0xC0000409, as `ExitStatus::code` gives it).
#[cfg(windows)]
const STATUS_STACK_BUFFER_OVERRUN: i32 = 0xC000_0409_u32 as i32;

fn entry(n: u128) -> OrderIntent<Paper> {
    OrderIntent {
        id: IntentId::from_u128(n),
        account: ACCOUNT,
        bot: None,
        symbol: Symbol::new("AAPL").unwrap(),
        spec: OrderSpec::new(
            Purpose::Entry,
            Decimal::from(10),
            OrderType::Limit {
                limit: Decimal::new(19025, 2),
            },
            TimeInForce::Day,
        )
        .unwrap(),
        risk_decision: RiskDecisionId::from_u128(n + 1000),
    }
}

fn append(path: &Path, line: &str) {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(f, "{line}").unwrap();
    f.sync_data().unwrap();
}

fn lines(path: &Path) -> Vec<Vec<String>> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| l.split(' ').map(str::to_string).collect())
        .collect()
}

fn state_name(s: IntentState) -> &'static str {
    match s {
        IntentState::Saved => "Saved",
        IntentState::Sent => "Sent",
        IntentState::Rejected => "Rejected",
        IntentState::NeverSent => "NeverSent",
        IntentState::Cancelled => "Cancelled",
        IntentState::Filled => "Filled",
    }
}

fn state_from(name: &str) -> IntentState {
    match name {
        "Saved" => IntentState::Saved,
        "Sent" => IntentState::Sent,
        "Rejected" => IntentState::Rejected,
        "NeverSent" => IntentState::NeverSent,
        "Cancelled" => IntentState::Cancelled,
        "Filled" => IntentState::Filled,
        other => panic!("unknown state {other}"),
    }
}

fn exec_line(e: &Execution) -> String {
    format!(
        "exec {} {} {} {}",
        e.exec_id,
        e.intent.as_u128(),
        e.qty,
        e.price
    )
}

fn exec_from(w: &[String]) -> Execution {
    Execution {
        exec_id: w[1].clone(),
        intent: IntentId::from_u128(w[2].parse().unwrap()),
        qty: Decimal::from_str(&w[3]).unwrap(),
        price: Decimal::from_str(&w[4]).unwrap(),
    }
}

/// An outbox in a file, one committed line per change, standing in for SQL Server.
struct FileOutbox(PathBuf);

impl Outbox<Paper> for FileOutbox {
    async fn save(&mut self, intent: &OrderIntent<Paper>) -> Result<(), OutboxError> {
        let id = intent.id.as_u128().to_string();
        if lines(&self.0).iter().any(|w| w[0] == "save" && w[1] == id) {
            return Err(OutboxError(format!(
                "intent {} is already saved",
                intent.id
            )));
        }
        append(&self.0, &format!("save {id}"));
        Ok(())
    }

    async fn set_state(&mut self, id: IntentId, state: IntentState) -> Result<(), OutboxError> {
        append(
            &self.0,
            &format!("state {} {}", id.as_u128(), state_name(state)),
        );
        Ok(())
    }

    async fn record_execution(&mut self, e: &Execution) -> Result<bool, OutboxError> {
        if lines(&self.0)
            .iter()
            .any(|w| w[0] == "exec" && w[1] == e.exec_id)
        {
            return Ok(false);
        }
        append(&self.0, &exec_line(e));
        Ok(true)
    }

    async fn load(&mut self) -> Result<Saved<Paper>, OutboxError> {
        let mut intents: Vec<(OrderIntent<Paper>, IntentState)> = Vec::new();
        let mut executions = Vec::new();
        for w in lines(&self.0) {
            match w[0].as_str() {
                "save" => intents.push((entry(w[1].parse().unwrap()), IntentState::Saved)),
                "state" => {
                    let id = IntentId::from_u128(w[1].parse().unwrap());
                    if let Some((_, s)) = intents.iter_mut().find(|(i, _)| i.id == id) {
                        *s = state_from(&w[2]);
                    }
                }
                "exec" => executions.push(exec_from(&w)),
                other => panic!("unknown outbox line {other}"),
            }
        }
        Ok(Saved {
            intents,
            executions,
        })
    }
}

/// A broker that keeps its orders and fills in a file, standing in for IBKR. It fills every order in full as it
/// arrives and reports the fill as an event.
struct FileBroker {
    log: PathBuf,
    events: mpsc::Sender<BrokerEvent>,
}

impl FileBroker {
    fn orders_for(log: &Path, n: u128) -> usize {
        let id = n.to_string();
        lines(log)
            .iter()
            .filter(|w| w[0] == "order" && w[1] == id)
            .count()
    }
}

impl ExecutionAdapter<Paper> for FileBroker {
    async fn submit(&self, intent: &OrderIntent<Paper>) -> Result<SubmitAck, AdapterError> {
        let n = intent.id.as_u128();
        append(&self.log, &format!("order {n}"));
        let e = Execution {
            exec_id: format!("X-{n}"),
            intent: intent.id,
            qty: intent.spec.qty(),
            price: Decimal::new(19020, 2),
        };
        append(&self.log, &exec_line(&e));
        self.events.try_send(BrokerEvent::Fill(e)).unwrap();
        Ok(SubmitAck {
            env: domain::Env::Paper,
            intent: intent.id,
        })
    }

    async fn cancel(&self, intent: IntentId) -> Result<(), AdapterError> {
        append(&self.log, &format!("cancel {}", intent.as_u128()));
        Ok(())
    }

    async fn orders(&self) -> Result<Vec<BrokerOrder>, AdapterError> {
        Ok(lines(&self.log)
            .iter()
            .filter(|w| w[0] == "order")
            .map(|w| BrokerOrder {
                intent: IntentId::from_u128(w[1].parse().unwrap()),
                status: BrokerStatus::Filled,
            })
            .collect())
    }

    async fn executions(&self) -> Result<Vec<Execution>, AdapterError> {
        Ok(lines(&self.log)
            .iter()
            .filter(|w| w[0] == "exec")
            .map(|w| exec_from(w))
            .collect())
    }
}

/// The child's crash hook. The fault-injection build uses the feature's [`execution::fault::AbortAt`], read from
/// `TRADING_FAULT`; the normal build, which has no such code, this file's own, which aborts the same way.
struct Hook(FaultPoint);

impl Faults for Hook {
    fn at(&self, point: FaultPoint) {
        #[cfg(feature = "fault-injection")]
        {
            let a = execution::fault::AbortAt::from_env().expect("TRADING_FAULT names a point");
            assert_eq!(a.0, self.0);
            a.at(point);
        }
        #[cfg(not(feature = "fault-injection"))]
        if point == self.0 {
            std::process::abort();
        }
    }
}

/// Run only by [`drill`] in a child process: sends entry 1 and applies its fill, aborting at the point named.
#[tokio::test]
#[ignore = "the child process of the kill drills"]
async fn child_runs_until_its_crash_point() {
    let (Ok(dir), Ok(point)) = (std::env::var("CRASH_DIR"), std::env::var("CRASH_POINT")) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let point = FaultPoint::from_name(&point).unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let broker = FileBroker {
        log: dir.join("broker"),
        events: tx,
    };
    let mut actor = AccountActor::new(ACCOUNT, broker)
        .with_outbox(FileOutbox(dir.join("outbox")))
        .with_faults(Hook(point));
    assert_eq!(actor.recover().await.unwrap(), Recovery::default());
    actor.place(&entry(1)).await.unwrap();
    let fill = rx.recv().await.unwrap();
    actor.on_event(fill).await;
    // Every point has passed without an abort: the parent sees a clean exit and fails.
}

struct After {
    dir: tempfile::TempDir,
}

/// Runs the child to its crash point and checks it ended by `abort()`, not by finishing or by a panic.
fn drill(point: FaultPoint) -> After {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "child_runs_until_its_crash_point",
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("CRASH_DIR", dir.path())
        .env("CRASH_POINT", point.name())
        .env("TRADING_FAULT", point.name())
        .output()
        .unwrap();
    let said =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "{point:?}: the child finished\n{said}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            out.status.signal(),
            Some(6),
            "{point:?}: not an abort\n{said}"
        );
    }
    // On Windows, Rust's abort() is a fast fail, which ends the process with STATUS_STACK_BUFFER_OVERRUN
    // (0xC0000409), not the C runtime's exit code 3. A panic would end it with 101.
    #[cfg(windows)]
    assert_eq!(
        out.status.code(),
        Some(STATUS_STACK_BUFFER_OVERRUN),
        "{point:?}: not an abort\n{said}"
    );
    After { dir }
}

impl After {
    fn broker(&self) -> PathBuf {
        self.dir.path().join("broker")
    }

    /// The restarted process, with the normal build's hook.
    fn restart(
        &self,
    ) -> (
        AccountActor<Paper, FileBroker, FileOutbox>,
        mpsc::Receiver<BrokerEvent>,
    ) {
        let (tx, rx) = mpsc::channel(8);
        let broker = FileBroker {
            log: self.broker(),
            events: tx,
        };
        let actor = AccountActor::new(ACCOUNT, broker)
            .with_outbox(FileOutbox(self.dir.path().join("outbox")))
            .with_faults(NoFaults);
        (actor, rx)
    }

    fn outbox_execs(&self) -> usize {
        lines(&self.dir.path().join("outbox"))
            .iter()
            .filter(|w| w[0] == "exec")
            .count()
    }
}

fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

#[tokio::test]
async fn a_crash_after_the_outbox_commit_never_sends_the_entry() {
    let after = drill(FaultPoint::AfterOutboxCommit);
    assert_eq!(FileBroker::orders_for(&after.broker(), 1), 0);
    let (mut actor, _rx) = after.restart();
    let r = actor.recover().await.unwrap();
    assert_eq!(
        r,
        Recovery {
            never_sent: vec![IntentId::from_u128(1)],
            ..Recovery::default()
        }
    );
    assert_eq!(
        actor.state(IntentId::from_u128(1)),
        Some(IntentState::NeverSent)
    );
    // Sending it again is refused by the outbox, before the broker sees it.
    assert!(matches!(
        actor.place(&entry(1)).await,
        Err(PlaceError::Outbox(_))
    ));
    assert_eq!(FileBroker::orders_for(&after.broker(), 1), 0);
    assert!(actor.positions().is_empty());
    // A second restart finds it never sent, and says nothing new.
    let (mut again, _rx) = after.restart();
    assert_eq!(again.recover().await.unwrap(), Recovery::default());
    assert_eq!(
        again.state(IntentId::from_u128(1)),
        Some(IntentState::NeverSent)
    );
}

#[tokio::test]
async fn a_crash_after_the_hand_off_adopts_the_order_and_its_fill_once() {
    let after = drill(FaultPoint::AfterHandOff);
    assert_eq!(FileBroker::orders_for(&after.broker(), 1), 1);
    assert_eq!(after.outbox_execs(), 0);
    let (mut actor, _rx) = after.restart();
    let r = actor.recover().await.unwrap();
    assert_eq!(
        r,
        Recovery {
            adopted: vec![IntentId::from_u128(1)],
            fills_applied: 1,
            ..Recovery::default()
        }
    );
    assert_eq!(actor.positions()[&aapl()], Decimal::from(10));
    assert_eq!(
        actor.state(IntentId::from_u128(1)),
        Some(IntentState::Filled)
    );
    assert!(matches!(
        actor.place(&entry(1)).await,
        Err(PlaceError::Outbox(_))
    ));
    assert_eq!(FileBroker::orders_for(&after.broker(), 1), 1);
    assert_eq!(after.outbox_execs(), 1);

    // A second restart rebuilds the same position from the outbox and applies nothing again.
    let (mut again, _rx) = after.restart();
    let r = again.recover().await.unwrap();
    assert_eq!(
        r,
        Recovery {
            fills_already_applied: 1,
            ..Recovery::default()
        }
    );
    assert_eq!(again.positions()[&aapl()], Decimal::from(10));
}

#[tokio::test]
async fn a_crash_after_the_first_fill_applies_it_once() {
    let after = drill(FaultPoint::AfterFirstFill);
    assert_eq!(FileBroker::orders_for(&after.broker(), 1), 1);
    // The fill was committed before the crash; positions hadn't followed yet.
    assert_eq!(after.outbox_execs(), 1);
    let (mut actor, _rx) = after.restart();
    let r = actor.recover().await.unwrap();
    assert_eq!(
        r,
        Recovery {
            fills_already_applied: 1,
            ..Recovery::default()
        }
    );
    assert_eq!(actor.positions()[&aapl()], Decimal::from(10));
    assert_eq!(
        actor.state(IntentId::from_u128(1)),
        Some(IntentState::Filled)
    );
    // The broker reports the fill again on reconnect: still 10 shares, and one execution in the outbox.
    actor
        .on_event(BrokerEvent::Fill(Execution {
            exec_id: "X-1".into(),
            intent: IntentId::from_u128(1),
            qty: Decimal::from(10),
            price: Decimal::new(19020, 2),
        }))
        .await;
    assert_eq!(actor.positions()[&aapl()], Decimal::from(10));
    assert_eq!(after.outbox_execs(), 1);
    assert_eq!(FileBroker::orders_for(&after.broker(), 1), 1);
}

#[tokio::test]
async fn without_a_crash_the_child_runs_to_the_end() {
    // The drill's own check: with no crash point reached, the child finishes and the fill is applied.
    let dir = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let mut actor = AccountActor::new(
        ACCOUNT,
        FileBroker {
            log: dir.path().join("broker"),
            events: tx,
        },
    )
    .with_outbox(FileOutbox(dir.path().join("outbox")));
    actor.place(&entry(1)).await.unwrap();
    actor.on_event(rx.recv().await.unwrap()).await;
    assert_eq!(actor.positions()[&aapl()], Decimal::from(10));
    assert_eq!(
        actor.state(IntentId::from_u128(1)),
        Some(IntentState::Filled)
    );
}
