# Freehand (Rust)

A Rust port of [Freehand](https://github.com/microsoft/FreeHand), an agent harness that leaves the decisions to the
model. The model gets a short system prompt, one `bash` tool, and control over its own context: it can read and edit
its own transcript (`transcript.json`) between turns.

This port is one program and needs no Python. It follows the Python version 0.1.3 and uses the same files, so the
Python and the Rust program can open each other's sessions. [PORTING.md](PORTING.md) lists what is ported and what is
not.

> **Freehand has no sandbox.** The model's commands run with your permissions and nothing asks first. Use a
> container or a VM for code you do not trust.

## Build

You need Rust 1.87 or newer. The port is built and tested on macOS. It targets Linux too, but no Linux build has
been tested yet.

```bash
cargo build --release            # the program is target/release/freehand
cargo install --path .           # or install it into ~/.cargo/bin
```

## Sign in

```bash
freehand login                   # ChatGPT plan, through the browser
freehand login openai            # or save an API key: openai, anthropic, openrouter, deepseek, gemini, ...
freehand status                  # what is signed in
```

An API key in the environment also works, for example `OPENAI_API_KEY` or `ANTHROPIC_API_KEY`.

## Use

```bash
freehand                                     # interactive session in the current directory
freehand -p "fix the failing test"           # one task without the interactive UI; the summary goes to stdout
freehand -p "fix the failing test" --json    # the same, with one JSON event per line
freehand -c                                  # continue the latest session in this directory
freehand --resume ID                         # resume a session by ID; --fork continues in a copy
freehand --provider anthropic --model claude-opus-5-5
freehand --provider openai-chat --api-base https://openrouter.ai/api/v1 --api-key-env OPENROUTER_API_KEY --model MODEL
freehand sessions                            # list, export or delete sessions
freehand trace                               # what each model call sent and got back
```

In the interactive mode, `/help` lists the commands. `!command` runs a command yourself and shares its output with
the model. Ctrl-C stops a turn, Ctrl-D leaves.

## Files

Everything lives in `$FREEHAND_HOME` (default `~/.freehand`):

| Path | What |
| --- | --- |
| `sessions/<id>/transcript.json` | what the model sees; the model may edit it |
| `sessions/<id>/log/` | `journal.jsonl` (every call, command and note), full command outputs, `result.md` |
| `sessions/<id>/.state/meta.json` | counters, tokens, cost |
| `trace/<id>/` | every request as sent, for `freehand trace` |
| `auth.json` | the sign-in and saved API keys (mode 0600) |
| `config.json` | your settings |

## Development

See [AGENTS.md](AGENTS.md) for the commands and the rules. The tests never call a real model API: they use a fake
server on 127.0.0.1.

The Python original is on the `Upstream` branch of this repository. [PORTING.md](PORTING.md) names the commit this
port follows.

## License

MIT, as the original. See [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
