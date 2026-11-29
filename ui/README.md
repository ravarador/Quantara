# ui: the dashboard (Doc 4; Stage 5, B41 and B42)

React 19, React Router 8 and TanStack Query, built by Vite into `dist/`, which tradingd serves from the `ui`
folder next to `tradingd.exe`. Every page lives under its environment, `/virtual/...`, `/paper/...` or
`/live/...`, and shows it: the badge in the top bar, the environment's colour, the tab title, and on Live a red
banner that stays on screen (ENV-7). B41 has the sign-in page, each environment's overview, and the health and
audit pages. B42 adds Settings with each account's risk limits (Doc 7, 7.7): a lowering applies at once without the
PIN; a Paper or Live raise asks for the PIN and waits 15 minutes and 5 seconds, shown with its countdown until it
starts; Live asks once more before it saves. The journal, review, search, watchlist and approval screens follow.

Needs Node.js 22.22 or later (React Router 8.5.3 asks for it; Vitest 5.1.2 accepts 22.12+, 24 and 26+).

```
npm ci
npm run typecheck   # TypeScript 7.0.2, for src/ and for e2e/
npm run build       # Vite 8.3.8, writes dist/
npm run watch       # rebuilds dist/ on every save
npm test            # Vitest 5.1.2 in jsdom, with MSW 3.0.8 standing in for tradingd
npm run e2e -- --project=chrome --project=msedge   # Playwright 1.65.1 in Chrome and Edge (check.ps1's step 10)
python3 mutate_ui.py   # 30 planted bugs, each must make the type check or the Vitest tests fail
```

`src/api/types.gen.ts` is written by ts-rs from the Rust API types in `crates/api/src/types.rs` whenever the Rust
tests run (Doc 14, 14.6); check.ps1 fails if it then differs from the committed file.

The browser tests in `e2e/` build the dashboard, then start `crates/api/examples/e2e.rs`: the real API and the
built pages on 127.0.0.1:18740, the same API without the Host allowlist on 18741, another page on 18750 and a
request log on 18760, so they run beside an installed tradingd on 8740. The in-memory backend has one user,
`tester`, whose password and PIN `playwright.config.ts` makes up for each run, and one account in each environment
with Doc 7, 7.2's default limits. Here in the Linux container only
the `chromium` project runs, with `PW_CHROMIUM_PATH` pointing at a Chrome binary.
`python3 -I scripts/planted.py browser`, from the repository root, plants 14 bugs the browser tests must catch.
