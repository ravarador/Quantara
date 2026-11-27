"""Runs a program on a new pseudo-terminal and answers its prompts like a person, for tradingctl's tests (B12).

Reads one JSON object from stdin, so no answer is ever written to a file or put on a command line:
    {"argv": ["path/to/tradingctl", "user", "create", ...],
     "steps": [{"prompt": "Username", "answer": "trader", "hidden": false}, ...]}
For each step it waits until the prompt's text has appeared, and for a hidden step until the terminal's echo is off
too, then types the answer and Enter. Then it waits for the program to end and writes one JSON object to stdout:
    {"status": the exit code, or -signal, "transcript": everything the program wrote to the terminal,
     "echo_off": [whether echo was off when each hidden answer was typed], "missing": the first prompt never seen}

Linux only: it needs pty and termios. Run it with python3 -I, which keeps its imports to the standard library.
"""
import json
import os
import pty
import select
import sys
import termios
import time

PROMPT_TIMEOUT = 20.0
ECHO_TIMEOUT = 3.0
EXIT_TIMEOUT = 60.0


def main():
    spec = json.load(sys.stdin)
    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.execv(spec["argv"][0], spec["argv"])
        finally:
            os._exit(127)
    out = bytearray()
    ended = False

    def pump(timeout):
        """Reads what the program wrote, for up to `timeout` seconds. False once the terminal has closed."""
        nonlocal ended
        if ended:
            return False
        r, _, _ = select.select([fd], [], [], timeout)
        if r:
            try:
                chunk = os.read(fd, 65536)
            except OSError:
                chunk = b""
            if not chunk:
                ended = True
                return False
            out.extend(chunk)
        return True

    def echo_is_off():
        return not termios.tcgetattr(fd)[3] & termios.ECHO

    echo_off = []
    missing = None
    seen = 0
    for step in spec["steps"]:
        prompt = step["prompt"].encode()
        deadline = time.monotonic() + PROMPT_TIMEOUT
        while out.find(prompt, seen) < 0 and time.monotonic() < deadline:
            if not pump(0.05):
                break
        at = out.find(prompt, seen)
        if at < 0:
            missing = step["prompt"]
            break
        seen = at + len(prompt)
        if step["hidden"]:
            deadline = time.monotonic() + ECHO_TIMEOUT
            while not echo_is_off() and time.monotonic() < deadline:
                pump(0.001)
            echo_off.append(echo_is_off())
        os.write(fd, step["answer"].encode() + b"\r")

    deadline = time.monotonic() + EXIT_TIMEOUT
    while time.monotonic() < deadline and pump(0.1):
        pass
    if not ended:
        os.kill(pid, 9)
    _, status = os.waitpid(pid, 0)
    code = os.waitstatus_to_exitcode(status)
    os.close(fd)
    json.dump(
        {
            "status": code,
            "transcript": out.decode("utf-8", "replace"),
            "echo_off": echo_off,
            "missing": missing,
        },
        sys.stdout,
    )


if __name__ == "__main__":
    main()
