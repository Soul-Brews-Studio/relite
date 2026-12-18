# relite — relic5-lite

relic5's read commands for **one session**, read straight from the session's JSONL transcript.
No hub, no database, no network: give it a session id, an 8-char prefix or a path, and it works
offline on any machine, including on a session that is still being written and not indexed yet.

One Rust file (`main.rs`, ~1,800 lines with comments), three crates (`serde_json`, `regex`, `chrono`).

```
relite tail -f                           # every session on this machine, live
relite tail 840b12d9 --human             # one session: what the human typed and what came back
relite find whisperkit ane               # the newest turns holding every word, no index
```

Lives beside [relic5](https://github.com/Soul-Brews-Studio/relic5): relic5 searches every machine
through its hub; relite reads one machine's files directly, even a session not indexed yet.

## Install

Prebuilt (macOS, Apple silicon), from [Releases](https://github.com/Soul-Brews-Studio/relite/releases):

```
gh release download --repo Soul-Brews-Studio/relite --pattern 'relite-*-aarch64-apple-darwin.tar.gz'
tar xzf relite-*-aarch64-apple-darwin.tar.gz && mv relite ~/.local/bin/
relite --help
```

From source (any OS with Rust):

```
cargo install --git https://github.com/Soul-Brews-Studio/relite --locked
relite --help
```

Update: run the same command again.

## Commands

| command | what | relic5 equivalent |
|---|---|---|
| `relite tail [<s>…] [--role user\|assistant] [--human] [--since 2h] [--n 50] [-f] [--full]` | the newest messages; `-f` follows the file (polls every 1 s, `--interval S`). **No session: every session on this machine** written in the last day (`--since`), merged by time, the way `relic5 tail` shows the fleet; narrow with `--oracle`, `--path`, `--here`; `-f` also picks up sessions that start later. Each file is read from its end, starting with the last 2 MB. Every window then grows four times each round, but only while it starts after the n-th newest row over all files (at most 256 MB a file, about 1 s). A big transcript costs only the part that can be shown. Copies are dropped before the newest `--n` are taken, so `--n 50` prints 50 rows | `relic5 tail` |
| `relite chain <s> [--before 3] [--after 3] [--scope auto\|worktree\|repo] [--gap-hours 6]` | time travel: the sessions before and after one in the same worktree (the repo when it is alone there), oldest first, each with its first ask and last reply; gaps over 6 h and sessions that ran side by side are marked | `relic5 chain` |
| `relite conversation <s> [--tools] [--role user] [--human] [--offset 0] [--limit 0] [--json]` | the whole session, every turn in full | `relic5 conversation` |
| `relite recap <s> [--limit 20\|0]` | turns asked, tools, files edited, how it ended | `relic5 recap` |
| `relite handoff <s> [--role user]` | paste-ready block for a new session's first prompt | `relic5 handoff` |
| `relite show <s> <seq> [--before 2] [--after 2]` | turn `<seq>` of `conversation` (1 = first) in full, with neighbours and its `file:line` | `relic5 show` (takes a turn number, not a hub uid) |
| `relite where <s>` | the file a session id resolves to | — |
| `relite sessions [--oracle NAME] [--path WORDS] [--here] [--since 2d] [--n 20]` (alias `ls`) | newest sessions first: time, id, size, repo, worktree/path, title. `--since 2d` = written in the last 2 days; `--oracle purrbot` = repo `purrbot` or `purrbot-oracle`; `--path book12` = every word in the session's folder; `--here` = this folder only; `--group` = one line per checkout when the same oracle lives in many places, each with the `--path` that picks it | — |
| `relite find <words>… [--n 20] [--since 30d] [--role user\|assistant\|tool] [--tools] [--self] [--human] [--full] [--oracle NAME] [--path WORDS] [--here]` | the newest turns on this machine that hold every word (case-blind, Thai as is), oldest first like `tail`, each with its session id. `--tools` also matches tool calls, `--self` keeps the session it is typed in. No index: see [Finding without an index](#finding-without-an-index-relite-find) | `relic5 search` (ranked, every machine) |

`<s>` is a full session id, a prefix, or a path to a `.jsonl`. Looked for only in
`$RELITE_CLAUDE` (default `~/.claude/projects/*/`) and `$RELITE_CODEX` (default
`~/.codex/sessions/YYYY/MM/DD/`), never a sweep of `~`. A prefix that matches more than one file
prints every candidate and exits 2.

Extra flags relic5 does not have: `--human` takes Claude Code's mid-turn wrapper ("The user sent a
new message while you were working: …") off a typed message and drops agent traffic from user turns
(`[from …]`, `<pasted_content`, `<channel …>`); `--no-subagents` reads the main file only. Counts
without `--human` stay relic5's.

Known gap: every `<pasted_content` turn counts as agent traffic, so `--human` also drops text a person
pasted. A brief another agent sends through `herdr agent prompt` and a human's paste look the same in the
transcript. On one real session this dropped 2 of 29 user turns: an agent brief and a pane report.
Whether a human's paste should stay is still an open question.

## After a compaction: `relite hook`

A compaction replaces the conversation with a summary, a paraphrase. `relite hook` puts the last
turns back word for word. It is a Claude Code `SessionStart` hook with matcher `compact`, which
fires right after a compaction: it reads the hook JSON on stdin (`transcript_path`), takes the
newest turns, up to 2 × `--n` (20 by default; agent traffic dropped as with `--human`, long turns cut),
and prints them as `hookSpecificOutput.additionalContext`, under the 10,000-character cap
(`--max 9000`). It reads the file from its end, growing the window until it holds the turns it prints (see
[Why the window grows](#why-the-window-grows)), and never fails the session:
anything wrong prints nothing and exits 0.

In `.claude/settings.local.json` (one checkout) or `~/.claude/settings.json` (every session):

```json
{
  "hooks": {
    "SessionStart": [
      { "matcher": "compact",
        "hooks": [ { "type": "command", "command": "~/.local/bin/relite hook --n 10", "timeout": 20 } ] }
    ]
  }
}
```

Try it without compacting: `echo '{"transcript_path":"'$(relite where <id> | cut -d' ' -f2)'"}' | relite hook`.


### Before a compaction: PreCompact

As a `PreCompact` hook, `relite hook` prints instructions for the summary instead of turns: the
SessionStart hook will bring the last turns back word for word, so the summary should spend its words on open
tasks, decisions and their reasons, the user's rules, exact paths, commit ids and PR numbers. It says how
many turns come back, up to 2 × `--n` (20 by default); give PreCompact the same `--n` as SessionStart.
(`PostCompact` cannot add context for the model, so the turns stay on SessionStart.)

```json
{"PreCompact": [{"matcher": "manual|auto", "hooks": [{"type": "command", "command": "relite hook", "timeout": 10}]}]}
```

### The last session: `relite last`

`relite last` prints the previous session in this folder the way `relite tail` does (default `--n 20`; any tail
option works: `--human`, `--full`, `--role user`, `-f`). It makes the same pick as `relite hook --last` below: the
newest other session with a typed turn that no other Claude Code is running. Typed inside a session
(`! relite last`), that session itself is skipped, so it shows the one before. The chosen id and file go to
stderr. When there is none it exits 1 and prints `relite ls --here`.

### Finding without an index: `relite find`

```
relite find whisperkit ane              # the newest 20 turns holding both words
relite find ถอดเสียง --role user --n 5    # Thai works as typed
relite find relite --here --since 7d    # this folder, the last week
relite find '"$PANE"' claude --tools --self   # a command that ran, in this session too
relite find gb300 rsync --role tool      # tool calls only
```

There is no index, so `find` goes back in time instead: session files newest first, 64 a round, searched in
parallel for the longest word as raw bytes (the way it sits inside the JSON, so `"` and `\` still match). Only a
line that holds every word is parsed, and a turn counts when its own text holds every word: words that are only in
a tool's output or a hook's line do not make a hit. A short word like `ane` is also inside `pane` and `plane`;
parsing whole files that merely held it made one search take 108 s, and parsing only the lines made it 1.9–2.9 s. It stops once it has `--n` turns and the next file
was last written before the n-th newest of them, since an older file cannot hold a newer turn. A rare word is
found quickly when it is recent. A word in no file reads every file: 70,146 files, 132.6 GB, in 25–32 s on m5 (measured 2026-12-15).

The summary goes to stderr: how many turns and sessions, how far back it went, how many files and GB it read, and
the commands to go further back (`--n`) or to read a session (`relite tail <id> --human`). Typed inside a Claude
Code session, that session is left out (it is where the words were just typed). Subagent files are not searched,
the same default as relic5's search.

Tool calls (`--tools`, or `--role tool` for them alone) are matched on the whole call: its description and its full
command, path, pattern, url, query or prompt, never cut short. They print as `tool:<name>`. Without the flag a tool
call is never a hit, so plain `find` stays about what was said. By default the session `find` is typed in is left
out (the words were just said there); `--self` keeps it, for "what did I run an hour ago".

### A new session: `relite hook --last`

With `--last`, the hook ignores the new session's (empty) transcript and prints the last turns of the
newest *other* session in the same folder, so a fresh `claude` (or `/clear`) starts knowing where the
previous one stopped. A folder with no earlier session prints nothing.

Two agents can share a checkout, so the newest other transcript may belong to a session that is still
running. `--last` skips any session that a live Claude Code holds in `~/.claude/sessions/<pid>.json`
(`RELITE_CLAUDE_SESSIONS` moves that folder). It never skips one held by its own claude, which still holds
the session it just cleared after `/clear`. Liveness comes from one `ps`; with no `ps`, nothing is skipped.

```json
{"matcher": "startup|clear", "hooks": [{"type": "command", "command": "relite hook --last --n 10", "timeout": 20}]}
```
### Why the window grows

A transcript is mostly not turns. On one real 16 MB session, the text of user and assistant turns was 0.6% of
the bytes. The rest:

- `api-request-blob` copies: 20%
- `hook_success` attachments: 19% (each tool call writes three, about 3.9 KB each)
- inline base64 screenshots: 10% (0.5 MB each)
- tool results and thinking

So a fixed byte window does not hold a fixed number of turns. On the 80 newest sessions of one machine:

- The last typed turn was more than 2 MB from the end in 7 sessions, and 13.5 MB back in the farthest.
- The 20th-last turn was more than 8 MB back in 2 of the 24 sessions that have 20 turns.

`relite hook`, `--last` and `chain` (the last answer) therefore start with the last 2 MB and read four times more
each round until the turns they need are in, the file starts, or 256 MB has been read. `tail` with no session
grows its windows together, each only while it starts after the n-th newest row over all files.
A full parse runs at about 250 MB/s: 849 MB in 3.3 s.

## Examples (on the fixtures in `fixtures/`)

```
$ export RELITE_CLAUDE=fixtures/claude RELITE_CODEX=fixtures/codex

$ relite where aaaaaaaa
relite: 'aaaaaaaa' matches 2 sessions; give more of the id, or the path:
  aaaaaaaa-1111-1111-1111-111111111111  fixtures/claude/-proj-demo/aaaaaaaa-1111-1111-1111-111111111111.jsonl
  aaaaaaaa-2222-2222-2222-222222222222  fixtures/claude/-proj-other/aaaaaaaa-2222-2222-2222-222222222222.jsonl
(exit 2)

$ relite tail aaaaaaaa-1111 --role user
2026-12-01T08:00 m5        user      demo session             fix the bug please
2026-12-01T08:02 m5        user      demo session             /goal ship it
2026-12-01T08:03 m5        user      demo session             [from pulse] status?

$ relite conversation aaaaaaaa-1111 --role user --human
aaaaaaaa-1111-1111-1111-111111111111  demo session
-proj-demo  2026-12-01T08:00 .. 2026-12-01T08:05 +07  2 turns

── 2026-12-01 08:00 user
fix the bug please

── 2026-12-01 08:02 user
/goal ship it

$ relite recap aaaaaaaa-1111
aaaaaaaa-1111-1111-1111-111111111111  demo session
-proj-demo  2026-12-01T08:00 .. 2026-12-01T08:05 +07  3 turns asked, 3 shown
  2026-12-01T08:00  fix the bug please
  2026-12-01T08:02  /goal ship it
  2026-12-01T08:03  [from pulse] status?
tools: Bash 1, Edit 1
files edited: /src/a.txt
ended 2026-12-01T08:04: Done.

$ relite handoff aaaaaaaa-1111 --role user
Handoff from session aaaaaaaa-1111-1111-1111-111111111111 (demo session), 3 turns over 0.1 h; median gap 2 min, longest 0.0 h.

[2026-12-01 08:00] me: fix the bug please
me: /goal ship it
[2026-12-01 08:03] me: [from pulse] status?

$ relite show aaaaaaaa-1111 4 --before 1 --after 1
   2026-12-01 08:00 assistant: subagent report
── 2026-12-01 08:02 user  aaaaaaaa-1111-1111-1111-111111111111  fixtures/claude/-proj-demo/aaaaaaaa-1111-1111-1111-111111111111.jsonl:8
/goal ship it

   2026-12-01 08:03 user: [from pulse] status?
```

## What counts as a turn (same as relic5)

relite replays the pipeline that fills relic5's hub, so its turn counts are relic5's:

1. **relic4-scan** `engine.rs extract`: `message.role` + text blocks (`text`, `input_text`,
   `output_text`) of Claude, Codex (`response_item` / `message`) and omp lines; developer / system /
   tool results are not text. A line without a timestamp takes the file's last one
   (`api-request-blob` lines). A row belongs to the `sessionId` written on its line: subagent files
   (`<id>/subagents/**`) count with their parent, and the leading lines of a resumed or forked file
   belong to the session it came from.
2. **relic-extract** `clean.rs` defaults: `<system-reminder>` stripped, a slash command becomes
   `/name args` (no args: dropped), messages starting with `<task-notification>`,
   `<local-command-stdout>`, … or `Stop hook feedback:`, `[Request interrupted by user`, … dropped.
3. **msgkey**: the same (role, time, text) written twice is one row.
4. **relic5 `recap._fold_repeats`**: a user turn saying what the previous one said, within
   30 minutes, is its second copy (Claude Code stores a prompt when typed and again when submitted).

## Measured against relic5 (2026-12-15, m5)

`relic5 conversation <id>` (hub) vs `relite conversation <id>` (file), turn counts:

| session | hub all | relite all | hub `--role user` | relite `--role user` |
|---|---|---|---|---|
| e6eaf465 | 557 | 557 | 216 | 216 |
| 88f04503 | 1491 | 1491 | 341 | 341 |
| bcc75a62 | 201 | 201 | 57 | 57 |
| e3c25495 | 8 | 8 | 5 | 5 |
| ccf1530d | 7 | 7 | 3 | 3 |
| dc717bd4 | 2 | 2 | 1 | 1 |
| 0bec504c | 619 | 620 | 200 | 201 |
| 43e40d24 | 664 | 335 | 221 | 78 |

Six of eight are equal. The two gaps, both understood:

- `0bec504c` +1: two rows share one millisecond (an `api-request-blob` line has no time and takes the
  line before it), and the hub orders a tie by md5 of the msgkey (`ORDER BY ts, min(msgkey)`), so a
  repeated "ok" lands next to its twin there and is folded. relite keeps file order on a tie.
- `43e40d24`: the session was resumed into another session's file, whose leading lines still carry
  `43e40d24`'s id; the hub files them under it. relite reads only the files named for the session
  (plus its subagents). Finding them would mean reading every file of the project folder: not done.

No hub needed: under `sandbox-exec -p '(version 1)(allow default)(deny network*)'`, `curl` to the hub
fails ("Could not resolve host") and `relite conversation e6eaf465` still prints 557 turns, rc 0.

## Not here

Ranked search (BM25, semantic), embeddings, readings, arc, at, other machines, the TUI: use relic5. `relite find` is a
plain scan of this machine's files, newest first.
Read-only: nothing under `~/.claude` or `~/.codex` is ever written.

## Development

```
cargo test            # fixtures in fixtures/ are hand-written, never copied from a real transcript
cargo build --release
```
