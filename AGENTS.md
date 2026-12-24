# Rules for coding agents in this repository

This is the Rust port of the Python Freehand. Freehand loads this file into the first message of a session started
here. Other agents that read `AGENTS.md` do the same.

## Branches

- `main`: the Rust code.
- `Upstream`: the Python Freehand, tracking `upstream/main` (`https://github.com/microsoft/FreeHand`). Use it to
  read the original (`git show Upstream:src/freehand/runtime/agent.py`) and to compare behaviour.
- [PORTING.md](PORTING.md) names the upstream commit this port follows, maps every Python file to its Rust file,
  and lists what is not ported. When you port an upstream change, update the commit there in the same change.

## Commands

```bash
cargo build                                   # debug build: target/debug/freehand
cargo test                                    # all tests (unit tests, tests/agent_flow.rs, tests/repo_rules.rs)
cargo test --lib compaction                   # targeted unit tests (fast: run this while iterating)
cargo test --test agent_flow                  # the agent loop against a fake model server
cargo clippy --all-targets                    # lint; must print no warning
cargo fmt                                     # rustfmt.toml: max_width = 120
```

Compare the model-visible strings with the Python code (needs a checkout of the Python Freehand at
`$FREEHAND_PY`, for example a `git worktree add ../FreeHand-py Upstream`):

```bash
cargo run -q --example dump_specs > /tmp/rs_specs.json && PYTHONPATH=$FREEHAND_PY/src python3 -c "import json; from freehand import questions; from freehand.runtime import agent; rs=json.load(open('/tmp/rs_specs.json')); print(rs['tools']==agent.tool_specs('root'), rs['headless_tools']==agent.tool_specs('root', interactive=False), rs['config']==agent.DEFAULT_CONFIG, rs['user_input']==questions.SPEC)"
```

All four values must be `True`.

## Layout

- `src/runtime/`: the agent loop (`agent.rs`), the providers (`providers/`), compaction, sign-in, call trace, HTTP.
  This part must not depend on the interface (`cli.rs`, `repl.rs`, `render.rs`, `tui.rs`).
- `src/session.rs`: sessions, settings, connections, the first message's context block.
- `src/cli.rs`: the command line and the headless mode. `src/repl.rs`, `src/render.rs` and `src/tui.rs` (the input
  box, its footer, the `?` shortcuts, the model picker): the interactive mode.
- `src/pyjson.rs`: JSON output that is byte-identical to Python's `json.dumps`.
- `src/prompt.md`: the system prompt, the same text as the Python `src/freehand/prompt.md`.
- `tests/agent_flow.rs`: offline end-to-end tests. A fake HTTP server on 127.0.0.1 scripts the model APIs.

## Rules

- The on-disk formats are shared with the Python Freehand: session files, `auth.json`, settings, the call trace.
  Write JSON only through `pyjson` and keep the key order of the Python code. A change here needs a test.
- What the model sees (`prompt.md`, the tool descriptions in `tool_specs`, the status line, harness notes, the
  first message's context block in `session::context_block`) must stay equal to the Python version. Change it only
  together with the same upstream change, and ask first.
- Do not add a feature that decides something for the model: no plan mode, todo tool, sub-agent tool, automatic
  compaction or approval prompt.
- A change in behaviour comes with a test. A bug fix starts with a test that fails. Never call a real model API from
  a test.
- `VERSION` in `src/runtime/agent.rs` is the upstream version the port follows; it goes where Python writes its
  version (`meta.json`, the User-Agent, the JSON events). `version` in `Cargo.toml` is the release of the port:
  `VERSION`, or `VERSION-r<N>` for the Nth later release on the same upstream version (Homebrew upgrades only when
  the version changes). The banner, the window and `--version` show it. `scripts/bump-version.sh` sets both.

## Release

1. `scripts/bump-version.sh`, commit, `git push origin main`.
2. `scripts/publish.sh`: builds, signs and notarizes the disk image, creates the GitHub release `v<version>` and
   updates the Homebrew cask in `shchahrykovich/homebrew-apps` (`scripts/update-tap.sh`).
   `FH_RELEASE_NOTES` sets the release text.
- Lines are at most 120 characters (`tests/repo_rules.rs` checks the Rust files). Comments say why, not what.
- Never write credentials, tokens or the contents of `~/.freehand/auth.json` to a log, transcript or test fixture.
- Do not commit temporary debugging or reproduction artifacts.
- Commit only your own changes. Do not push or tag unless asked.
