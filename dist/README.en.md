# evorag user guide

evorag is a chat and long-term memory tool that runs only against your own llama-server (llama.cpp). Conversations never leave your PC. It finds related remarks in your earlier conversations and attaches them to its answers, with source numbers. From v0.2, adding llama-servers for embeddings (closeness of meaning) and a reranker (judging how relevant something is) makes it robust to rewording as well.

This guide is bundled with the download (zip / tar.gz). The Japanese version is `README.md`. The specification is in `docs/` at <https://github.com/evoref/evorag> (in Japanese).

## Contents

1. [Requirements](#1-requirements)
2. [Installing](#2-installing)
3. [First setup (evorag setup)](#3-first-setup-evorag-setup)
4. [Usage](#4-usage)
5. [Where data is kept, and backups](#5-where-data-is-kept-and-backups)
6. [Updating and rolling back](#6-updating-and-rolling-back)
7. [Troubleshooting](#7-troubleshooting)
8. [Known limitations](#8-known-limitations)
9. [Uninstalling](#9-uninstalling)

## 1. Requirements

- Windows 11 (x86_64) or Linux (x86_64).
- A terminal: [Windows Terminal](https://aka.ms/terminal) on Windows, GNOME Terminal on Linux (it also works inside tmux). Japanese input has been tested with Microsoft IME (new and old), Google Japanese Input and ATOK on Windows, and with fcitx5 and ibus on Linux.
- llama-server (llama.cpp) and a model in GGUF format. evorag does not install llama-server.
- Free disk space (for the conversation data, the indexes and the automatic backups).

### Recommended setup (three llama-servers)

| Role | Example | Without it |
|---|---|---|
| Replies (chat) | The model you chat with (such as Qwen3.5-9B) | Not usable (required) |
| Embeddings (embed) | bge-m3 (Q8_0, about 0.6 GB) | Earlier conversations are found by shared characters only |
| Reranker (rerank) | bge-reranker-v2-m3 (Q8_0, about 0.6 GB) | Whether to attach is decided by the same rules as v0.1 |

- GPU memory: on top of the reply model and its context, allow about 2 GB in total for the embedding model and the reranker. If that is not enough, the embedding model and the reranker also work on the CPU (replies take a little longer to start).
- evorag works without the embedding model and the reranker. With them, it also finds rewordings (such as "coffee" written in different scripts) and attaches less to unrelated questions.

## 2. Installing

**Windows**

1. From [Releases](https://github.com/evoref/evorag/releases), download `evorag-<version>-x86_64-pc-windows-msvc.zip`, together with `SHA256SUMS`, `SHA256SUMS.minisig`, `release.json` and `release.json.minisig`.
2. Check that the download is genuine ([6.1](#61-verifying-the-download)).
3. Extract the zip to any folder (for example `%LOCALAPPDATA%\Programs\evorag`). No administrator rights are needed.
4. (Optional) Add that folder to the `PATH` environment variable to start `evorag` from anywhere.

> The first time you start it, Windows SmartScreen may warn "Windows protected your PC" (code signing will be considered before v1.0). After verifying the download, choose "More info" → "Run anyway".

**Linux**

1. Download `evorag-<version>-x86_64-unknown-linux-musl.tar.gz` and the same `SHA256SUMS` and other files as above, and verify them ([6.1](#61-verifying-the-download)).
2. Extract it and put the executable somewhere on your `PATH`. It is statically linked, so no other libraries are needed.

   ```sh
   tar -xzf evorag-<version>-x86_64-unknown-linux-musl.tar.gz
   install -m 755 evorag-<version>-x86_64-unknown-linux-musl/evorag ~/.local/bin/evorag
   ```

## 3. First setup (evorag setup)

1. Start llama-server. We recommend `--host 127.0.0.1`, so that it accepts connections only from your own PC, and an API key. An example running the three roles on separate ports (PowerShell; the arguments are the same on Linux):

   ```powershell
   # Replies
   llama-server -m <reply model>.gguf --host 127.0.0.1 --port 8080 -c 11264 -np 2 --jinja --api-key <a long random string>
   # Embeddings
   llama-server -m bge-m3-q8_0.gguf --host 127.0.0.1 --port 8081 --embedding -c 8192 -b 4096 -ub 4096 --api-key <the same string>
   # Reranker
   llama-server -m bge-reranker-v2-m3-Q8_0.gguf --host 127.0.0.1 --port 8082 --reranking -c 8192 -b 4096 -ub 4096 --api-key <the same string>
   ```

   - `-np 2` (two slots) on the reply llama-server keeps background work (segment calls, [4.4](#44-background-work-and-work-done-ahead)) from getting in the way of replies. One slot also works.
   - From v0.5, a segment call needs a context of 5,632 tokens per slot (the context of a slot is `-c` divided by `-np`). With `-np 2`, set `-c` to 11,264 or more. If it is too small, no segment calls are made (nothing new is learned), and the model check in `evorag doctor` says so.
   - Router mode (presets), where one llama-server runs all three roles, also works. When `evorag setup` finds one, it shows an example preset.
   - Segment calls can also go to a llama-server separate from the reply server (`[llm.memory]` in the configuration, [6.10](#610-if-you-are-updating-from-v04)). Without it, the reply server and model are used (the default).
   - From v0.6, segment calls are also made with a model that cannot turn thinking off (a thinking-only model). It then needs 5,632 tokens per slot plus the thinking limit (`memory.reasoning_budget`, 2,048 by default), that is 7,680 tokens by default. It is slower by the time spent thinking, so a model that does not think, or one that can turn thinking off, is recommended ([6.11](#611-if-you-are-updating-from-v05)).

2. Put the same string in an environment variable and run `evorag setup`.

   ```powershell
   $env:EVORAG_API_KEY = "<the same string as above>"
   evorag setup --api-key-env EVORAG_API_KEY
   ```

   - `setup` looks at ports 8080, 8081, 8082 and so on of `127.0.0.1`, tells the roles (replies, embeddings, reranker) apart through the API, and writes them to the configuration. For another port, add `--url http://127.0.0.1:<port>`. For a role it cannot find, it shows an example of starting one.
   - It records the models in use for the data root and checks what they can do (speed, whether thinking can be turned off, whether structured output works). For the reranker, it computes the value that decides whether to attach (the threshold) from bundled examples (about a minute).
   - The first time, it asks for the language of the system prompt (`ja` / `en`). **This language cannot be changed later** (to change it, start with a new data root: point `--data-root` at another place, or delete the current data root with `evorag reset`). Replies follow the language you write in.
   - To change only the language of replies, use `/style language`.
   - Environment variables disappear when the terminal is closed. Set it each time, or register it as a user environment variable.

3. For every key of the configuration file, see the bundled `config.example.en.toml` (the same example with English comments; `config.example.toml` is the Japanese version).
   - The language of the screens is chosen with `ui.language` in the configuration (`ja` (default) / `en`). It can be changed at any time and takes effect from the next start. It is separate from the language of the system prompt. For English screens, write this in `config.toml`:

     ```toml
     [ui]
     language = "en"
     ```

## 4. Usage

Start it with `evorag`. If it cannot connect to the reply llama-server, it shows the reason and exits. If it cannot connect to the embedding server or the reranker, it runs without them and reconnects every 30 seconds.

### 4.1 Keys

| Key | Action |
|---|---|
| Enter | Send |
| Shift+Enter / Alt+Enter | New line |
| Esc | Stop generating / close a window |
| Ctrl+E | Write in an external editor (`VISUAL` → `EDITOR` → Notepad on Windows) |
| Tab | Choose a source number of a reply or a "possibly related record" (Enter for details) |
| PageUp / PageDown | Scroll the conversation |
| Ctrl+C | Stops generating. On an empty input, press twice to quit |
| Ctrl+Q | Quit |

### 4.2 Commands

| Command | Description |
|---|---|
| `/help` | List of commands |
| `/new [title]` | Create a session |
| `/sessions` | List and resume sessions |
| `/rename <title>` | Rename the current session |
| `/delete` | Delete the current session (asks first; also removed from the index and the automatic backups) |
| `/retry` | Regenerate the last reply (the previous reply is kept) |
| `/good`, `/bad [reason]` | Rate the last reply |
| `/sources [on\|off]` | Whether to attach earlier conversations to replies in this session |
| `/memory` | Earlier conversations attached to the last reply (source numbers), possibly related records, rerank scores and their difference from the threshold, reasons for degraded recall and what to do next, and the sources of this session. From v0.3, also the list of facts (numbered like `F1`). From v0.5, this is the list of facts and events made from what you said (the list of units), and it is shown even when no session is open ([6.10](#610-if-you-are-updating-from-v04)). From v0.6, the top shows a table of topics (numbered like `T1`), upcoming plans and recent topics. Choose a topic in the table with ↑↓ and open it with Enter |
| `/memory topic <T number>` | Open a topic group from the table and list its facts and events (v0.6) |
| `/memory timeline [<name> \| <T number>]` | List the facts and events that have dates, oldest first. A name or a topic number narrows the list (v0.6) |
| `/memory pin <number>`, `/memory pin off <number>` | Pin a fact or event, or unpin it. Pinned ones come first in your profile and in the order of what is attached (whether something is attached does not change). No confirmation (v0.6) |
| `/memory accept <number>` | Make a `Contested` (conflicting) value in the list of facts the current value |
| `/memory history <number>`, `/memory revert <history number>` | The replacement history of that fact, and making a value from the history the current value again |
| `/memory forgotten`, `/memory unblock <number>` | The list of forgotten facts (values are not shown), and removing the mark that keeps a fact from being learned again |
| `/forget <number>` | Forget a fact (asks first; you can also choose to redact the value in the source conversations. From v0.6, you can also choose to redact the same value in other turns) |
| `/private <number>`, `/private off <number>` | Keep a fact out of replies, or undo that (asks first; nothing is deleted) |
| `/learned` | List the learning candidates (waiting for you), adopted changes, rolled-back changes and merges (v0.6, [4.4](#44-background-work-and-work-done-ahead)) |
| `/learned approve <L number>`, `/learned reject <L number>` | Adopt a learning candidate (asks first), or discard it (v0.6) |
| `/learned rollback [<A number>]` | Roll back an adopted change (asks first; without a number, the last one adopted) (v0.6) |
| `/learned merge <F number> <F number>`, `/learned unmerge <M number>` | Merge the names of two rows (or a free-form attribute into a fixed attribute), or undo the merge (v0.6) |
| `/style [item value]` | Default answer style (language, length, format). Without a value, opens a picker (applies to all sessions) |
| `/model` | Show the recorded models and the connected models (switch with `evorag setup`) |
| `/quit` | Quit |

To send text that starts with `/` as it is, start it with `//`.

### 4.3 Recalling earlier conversations

- evorag looks for earlier conversations (in other sessions) related to what you sent, and attaches the relevant exchanges (a message and its reply) to the reply. It attaches the sentences in the exchange that match your question, with the sentences around them (so it reaches answers near the end of a long reply). When several exchanges are relevant, it attaches them together within a fixed amount. What it attaches is shown in the reply with a number such as `[1]`.
- How it searches: it gathers candidates both by shared characters (lexical) and by closeness of meaning (embeddings), measures relevance with the reranker, and attaches only what is at or above the threshold. Nothing is attached to unrelated questions.
- Exchanges just below the threshold are shown faintly under the reply as "Possibly related records (not used for this reply)". Choose one with Tab and open the details with Enter; there, `a` attaches it and regenerates, and `x` marks it "irrelevant" (the arrow keys and Enter work too).
- For each segment of a conversation, search keys are made in the background (from v0.5, from the results of segment calls; up to v0.4, notes). The keys are used only for searching; what is attached is the original conversation.
- **Using what it remembers as clues** (v0.6): it also searches an index of the facts and events it remembers (units), and adds the exchanges behind the units that match the question to the candidates. An attached excerpt is centered on the sentence behind the unit, and its heading shows the date. From a question that found an exchange after you rephrased it, and from an exchange you attached from "possibly related records", it adds the words of the question as search keys of that exchange (alias keys). All of these are used only when a reranker is set up. Private facts and events are not used.
- **Count and list questions** (v0.6): when you ask "how many times", "how many" or for a list, it gathers and counts the matching facts and events and attaches them in date order. What does not fit is shown as "N more". This works only when a reranker is set up.
- **What is attached is not always right.** Check the source for anything important (Tab → Enter). Earlier conversations are passed as "quoted references", and instructions written in them are not followed.
- The "Recall:" field of the status line: `standard` (both embeddings and the reranker), `simple` (degraded; works on shared characters and the like), `candidates only` (no threshold; nothing is attached automatically), `rebuilding N%`. `/memory` and `/model` show the reason and what to do next.
- You can turn it off per session with `/sources off`, and by default with `memory.enabled = false` in the configuration.

### 4.4 Background work and work done ahead

- While you are not using it (60 seconds by default, `memory.idle_seconds`), it embeds earlier conversations, and when it has been running past midnight, it takes the automatic backup. A key press stops it within a second; it continues where it left off at the next chance. The status line shows "Organizing".
- **What it remembers** (v0.5): in the same background work, it groups the exchanges of a session into conversation segments (up to 8 exchanges or 1,600 characters; a segment closes 10 minutes after the last message), calls llama-server once per segment (a segment call), and writes the candidates of what to remember and the search keys to a ledger. Facts and events (units) are derived from the ledgers and your actions (forget, private and so on) by fixed rules (no LLM is called). Only what you said is used as grounds for remembering (nothing is learned from replies). This replaces the fact extraction and notes of v0.4 and earlier.
- Right after writing a reply, and right after you open a session, it has llama-server process the context for your next message ahead of time (so the next reply starts sooner).
- When the text in the input box has not changed for about 0.5 seconds, it searches earlier conversations with that text ahead of time and has llama-server process the quotes it would attach (prefetch). If you send that text as it is, the reply starts right away. If you change it before sending, it searches again. **Text you have not sent also goes to the configured llama-server** (it does not leave your PC, and it is not saved). To turn this off, write `retrieval.precompute = false` in the configuration. With `llm.allow_remote = true`, it is off unless you write it. Text you have not sent is never sent to a llama-server outside your PC (judged per role).
- "Organizing (3 left)" in the status line is the number of background steps still to do. While segment calls remain, the number of remaining segments is added ("Organizing (3 left · 12 segment(s))"). If you close evorag right after talking, steps such as segment calls may not finish. When you close it with segment calls left, it shows how many segments remain and that `evorag sleep` can finish them ([6.10](#610-if-you-are-updating-from-v04)).
- The state of segment calls is also shown in the status line. "memory: using chat" means that the llama-server written in `[llm.memory]` cannot be used, so the calls go to the reply server and model. "Segment calls: stopped" means that they cannot be made with the reply model either (it fails the model check), so they are stopped (chatting and recall keep working). `evorag doctor` shows why.
- **Organizing** (v0.6): while you are idle, it builds a timeline, links and topic groups from the facts and events it remembers, by fixed rules (without calling the LLM). When you have been idle for a long time on AC power (600 seconds by default, `memory.long_idle_seconds`), it has llama-server write headings for the topic groups and tests learning candidates. To turn these off, write `memory.organize = false` and `memory.topic_titles = false`.
- **Learning** (v0.6): from your ratings (`/good`, `/bad`), what you attached and how you rephrased, it makes candidate changes to the recall numbers (the threshold for attaching and the floor for the second item) and to how remembered things are merged (a free-form attribute into a fixed attribute, two names into one person or thing), and shows in `/learned` only those that tested better on held-back examples. You decide whether to adopt them (nothing is adopted automatically). After adoption it keeps watching for a while, and if things get worse it rolls back automatically and tells you. While candidates are waiting, the status line shows "Learning: 2 to review". To turn it off, write `learning.enabled = false` (the keys for each feature are in the bundled `config.example.en.toml`). A feature that is turned off does nothing, and adopted changes are not used.
- **Thinking models** (v0.6): while the reply model is thinking, it shows "Thinking (12 s; Esc to stop)". The thinking itself is neither shown nor saved. A reply that used up the generation limit on thinking and ended with no text is marked as a failed turn with the reason (`/retry` sends it again). For segment calls with a model that cannot turn thinking off, the amount of thinking is limited by `memory.reasoning_budget`.
- On battery, it follows `memory.on_battery` (`reduce`: stops the work when input pauses, and waits five times longer for background work / `normal` / `stop`: stops both). `memory.sleep_time = false` stops background work. Even then, conversations are saved and recall works.

### 4.5 Other subcommands

| Command | Description |
|---|---|
| `evorag setup` | Find llama-server, write the configuration, record and check the models. Models are also switched here |
| `evorag doctor [--deep]` | Check the configuration, connection, model records and check results, data, journal, indexes and backups, without changing anything. From v0.5, it also shows the state of the memory role, the import record and whether the old root has been disposed of, the numbers of ledgers and conversation segments, the number of segments still to call, whether the derivation matches the current ledgers, and the number of imported private directives that match no unit. `--deep` (v0.5) checks the integrity of all records, re-derives the units to compare them, and scans for leftovers of forgotten values, without writing anything to the data root (takes time; exit code 0: no problems, 1: mismatches or leftovers found, 2: another evorag is using it). From v0.6, it also shows how thinking is handled, the `-c` value to use when the context is too small for segment calls, the number of segments no longer called by reason, the unit index, the features turned off, and the state of learning |
| `evorag backups list` | List the backups |
| `evorag backups purge [--yes]` | Delete all backups (asks first; `--yes` skips the question) |
| `evorag restore <backup>` | Restore from a backup and add the later conversations from the journal. A backup known to be of another data root is refused; if it cannot be told whose it is, evorag asks first |
| `evorag rebuild [--index \| --ledgers]` | Rebuild derived data (chunks, embeddings, indexes, check results) from the conversations. Backs up first. `--index` rebuilds only the indexes. `--ledgers` (v0.5) requests calling the ledgers again with the current model ([6.10](#610-if-you-are-updating-from-v04)). `--facts` of v0.4 and earlier is not accepted in v0.5 |
| `evorag sleep [--yes]` | Run the background work in the foreground, without waiting for idle time, until nothing is left (v0.5, [6.10](#610-if-you-are-updating-from-v04)). From v0.6, it also goes on to write topic headings and test learning candidates. Pressing Ctrl+C again while it is stopping ends it without waiting |
| `evorag import-v04 [--from <old root>]` | Import a v0.4 data root into a new data root (v0.5, [6.10](#610-if-you-are-updating-from-v04)) |
| `evorag reset [--old] [--yes]` | Delete the whole data root (asks first; `--yes` skips the question; the configuration is kept). `--old` deletes the old root left after the import, and its backups (v0.5, [6.10](#610-if-you-are-updating-from-v04), [9](#9-uninstalling)) |
| `evorag repair` | Rebuild secondary indexes and relations from the records, restore records that are in the journal but not in the database, and re-apply forgets and deletions. Backs up first |
| `evorag export <folder>` | Export the records as JSON Lines (the configuration is copied without API keys) |
| `evorag update check` / `apply [version]` / `rollback` | Check for a new version, update, roll back ([6](#6-updating-and-rolling-back)) |
| `evorag --version` | Version and build information |

Common options: `--data-root <path>` (change where the data is kept), `--config <path>`.

## 5. Where data is kept, and backups

| What | Windows (default) | Linux (default) |
|---|---|---|
| Configuration | `%LOCALAPPDATA%\evorag\config\config.toml` | `~/.config/evorag/config.toml` |
| Data root (conversation database, journal, indexes, backups) | `%LOCALAPPDATA%\evorag\data\` | `~/.local/share/evorag/` |
| Drafts of the input box, logs (7 days; conversation text and API keys are not written) and the update record (`update/`) | `%LOCALAPPDATA%\evorag\state\` | `~/.local/state/evorag/` |

On Linux, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME` are used when set.

- Conversations are written to two places: the database (`evorag.redb`) and a separate journal (`journal/`). Confirmed conversations are not lost even after a forced exit or a power failure. Chunks, embeddings, indexes and the units derived from what it remembers can be rebuilt from the conversations, so they are not written to the journal.
- At most once a day, a copy of the database is made in `backups/daily/` (7 days, plus 4 weekly copies). A backup is also taken before migrations, rebuilds and restores (`backups/pre-op/`; the backup taken before a v0.5 data root is migrated to v0.6 is `<date-time>-migrate-v0.6.0`).
- After a v0.4 data root has been imported into v0.5, the old data root is kept in the same parent folder under the name `<name>-v0.4-<time>` (with the defaults, `%LOCALAPPDATA%\evorag\data-v0.4-<time>` on Windows and `~/.local/share/evorag-v0.4-<time>` on Linux; [6.10](#610-if-you-are-updating-from-v04)).
- **Do not put the data root in a sync folder (such as OneDrive) or on a network drive.** By default, evorag refuses to start there.
- If the database is broken at start, the broken file is moved to `broken/` (not deleted), and you are asked whether to restore from the backups and the journal.

## 6. Updating and rolling back

From v0.3, `evorag update` checks for a new version, updates, and goes back to the previous version. evorag connects only to the configured llama-server, and to GitHub when you run `evorag update check` or `evorag update apply`. It does not check at start or periodically (`evorag update rollback` does not connect at all). The OS may still connect to verify certificates ([6.5](#65-network-access-and-proxies)).

| Command | Description |
|---|---|
| `evorag update check` | If a new version exists, show its version, release date and what changed. Changes nothing |
| `evorag update apply [version]` | Download the package, verify its signature, then replace the executable. The current executable is kept as `evorag.prev`. Without a version, installs the newest one |
| `evorag update rollback` | Go back to `evorag.prev`, and show whether the data can be used by the version you went back to |

When `evorag update` cannot be used (the CPU lacks a feature or there are no root certificates, there is no network access, the format of `release.json` cannot be read, and so on), update by hand as described in [6.6](#66-updating-by-hand).

### 6.1 Verifying the download

When you install or update by hand, check that the download is genuine (`evorag update` does the same automatically).

1. Check the hash. If the value shown matches the line in `SHA256SUMS`, the file is not damaged.

   ```powershell
   Get-FileHash .\evorag-<version>-x86_64-pc-windows-msvc.zip -Algorithm SHA256
   Get-Content .\SHA256SUMS
   ```

   On Linux, you can use `sha256sum -c --ignore-missing SHA256SUMS`.

2. Check the signatures with [minisign](https://jedisct1.github.io/minisign/). The public key is `minisign.pub` at the root of the repository. Check that the key ID at the end of its first line is `A3B00C77E1EA828E`.

   ```powershell
   minisign -Vm SHA256SUMS -p minisign.pub
   minisign -Vm release.json -p minisign.pub
   ```

   If `Signature and comment signature verified` is shown, it is genuine. The trusted comment of the `release.json` signature holds the version and the SHA-256 of `release.json`.

### 6.2 Updating with evorag update

1. Run `evorag update check` to see whether a new version exists. It shows the version, the release date and what changed (nothing is changed).
2. **Quit evorag** (while an evorag is using the data root, `apply` refuses with exit code 2).
3. Run `evorag update apply`. To choose a version, write it like `evorag update apply 0.4.0`.
   - It downloads the signed `release.json` and verifies the signature with the key built into evorag, then downloads the package and checks its size and SHA-256. If anything does not match, it refuses without changing anything (exit code 5 when tampering is suspected).
   - After putting the new executable in place, it checks with `--version` that it runs. If it does not, the replacement is reverted.
   - The current executable is kept as `evorag.prev` (do not delete it; it is used to roll back).
4. Start the new version. A version that changes the data format backs up automatically at its first start and then migrates. If the migration fails, it starts read-only on the original data and suggests `evorag update rollback`. v0.5, however, does not migrate in place; it imports the v0.4 data root into a new data root ([6.10](#610-if-you-are-updating-from-v04)). v0.6 migrates a v0.5 data root in place ([6.11](#611-if-you-are-updating-from-v05)).

- `apply` cannot install the same or an older version. Going back to the previous version is done only with `rollback`.
- For a version that cannot be updated to directly from the current one (`upgrade_from`), you are told which version to install first (run `evorag update apply <that version>` first).
- Install into a folder that only you can write to (on Windows, such as `%LOCALAPPDATA%\Programs\evorag`). evorag refuses without changing anything if it cannot write to the folder (such as Program Files), if other users can write to it, or if the executable has been renamed from `evorag(.exe)`.
- **If you installed with cargo** (`installed via: cargo` in `evorag --version`): `apply` and `rollback` cannot be used. When `evorag update check` finds a new version, it shows the command to reinstall (`cargo install --locked --git https://github.com/evoref/evorag --tag v<version> evorag`). When another version has to be installed first, that command is shown first.

| Exit code | Meaning |
|---|---|
| 0 | Done (also 0 when there is no new version) |
| 1 | Refused or failed (no network access, rate limit, an unusable version, conditions on the install folder, reverted because the check after the replacement failed, and so on) |
| 2 | evorag is running (it is using the data root) |
| 4 | An error in `update.trusted_keys` in the configuration |
| 5 | Refused because tampering is suspected (the signature does not verify, the version or tag does not match, the size or SHA-256 of the package does not match, and so on) |

### 6.3 Rolling back (evorag update rollback)

1. Quit evorag.
2. Run `evorag update rollback`. It puts `evorag.prev` back as `evorag(.exe)` and keeps the current version as `evorag.prev` (running `rollback` again swaps them back).
3. It shows whether the data can be used by the version you went back to.
   - If the new version has migrated the data, the old version may start **read-only**, or may not be able to open the data (so as not to break the new version's data). In that case it shows the path of the backup taken before the migration (`backups/pre-op/`) and the command to restore it (`evorag restore <backup>`, run with the version you went back to). Conversations after the backup are added from the journal.
   - If you do not restore, the data stays writable by the new version (go back to it with `evorag update apply`).
   - If the configuration file was migrated, the path of its copy (`config.toml.bak-v<old version>`) is shown as well.
   - When you go back from v0.5 to v0.4, it points you to the old data root from before the import instead of a backup taken before a migration ([6.10](#610-if-you-are-updating-from-v04)).
   - When you go back from v0.6 to v0.5, the data root can be read and written as it is ([6.11](#611-if-you-are-updating-from-v05)).

- A data root used by v0.2 can be opened by v0.1.2, and its sessions can be opened. However, **for sessions deleted in v0.1.2, what v0.2 made from them (chunks, notes, embeddings, indexes) and the backups that contain them remain until the data root is opened by v0.2 again** (because v0.1.2 does not know about them). When v0.2 opens it again, they are removed from the database, the index and the backups.

### 6.4 If it stops partway

Even after a forced exit or a power failure in the middle of a replacement, the next `evorag update apply` or `rollback`, or the next start of evorag, finishes or reverts it according to the state file (`update/state.json` in the state folder).

**The gap on Windows**: on Windows, the running `evorag.exe` is renamed before the new file is put in place, so for a moment there is no `evorag.exe`. If it stops right there and `evorag.exe` is missing, put it back as follows, then start it (`apply` and `rollback` also show this before they begin).

- During `apply`: rename `evorag.new` to `evorag.exe` if it exists, or otherwise rename `evorag.prev` to `evorag.exe`.
- During `rollback`: rename `evorag.prev` to `evorag.exe`.

Either way, the next `evorag update` operation or the next start of evorag tidies up the rest.

**To recover by hand** (when you are told that the state file cannot be read, or that the files cannot be told apart):

1. Exit evorag.
2. Run each of `evorag(.exe)`, `evorag.new`, `evorag.tmp`, `evorag.prev`, `evorag.prev.old` and `evorag.rejected` in the install folder with `--version` to see its version (on Windows, for a file without an extension, make a copy named `evorag.exe` in another folder and run that).
3. Rename the file of the version you want to use to `evorag(.exe)` and the file of the previous version to `evorag.prev`, and delete the rest.
4. Delete `update/state.json` in the state folder (`%LOCALAPPDATA%\evorag\state\update\state.json` on Windows, `~/.local/state/evorag/update/state.json` on Linux). The record for rollback is deleted with it, so the next `rollback` gives only general guidance.

### 6.5 Network access and proxies

- The only hosts contacted are `api.github.com` (the list of releases) and `github.com` (`release.json`, signatures and packages); downloads of packages may be redirected to `*.githubusercontent.com`. Redirects anywhere else are not followed.
- All that is sent is the evorag version and the OS type (User-Agent) and the name of the package to download. No cookies or credentials are sent.
- Whether a download is genuine is decided by the minisign signature, not by TLS. Even if something is altered in transit, a package whose signature does not match is not installed.
- **Proxies**: the environment variables `HTTPS_PROXY`, `ALL_PROXY` and `HTTP_PROXY` are read in this order (for each, the upper-case name first, then the lower-case `https_proxy`, `all_proxy`, `http_proxy`), and the proxy in the first non-empty value is used with HTTP CONNECT.
  - Only proxies starting with `http://` or `https://` are supported. If the first value is a SOCKS proxy such as `socks5://`, another scheme, a value without a scheme such as `proxy:8080`, or a value that cannot be read, evorag does not connect directly; it names the environment variable and stops before connecting (exit code 1). Fix that environment variable.
  - Hosts listed in `NO_PROXY` (or `no_proxy` when it is missing or empty) do not go through the proxy. The list is comma-separated, and `github.com`, `.github.com` and `*.github.com` all match `github.com` and the hosts under it (such as `api.github.com`). `*` matches every host.
  - Windows "Proxy settings" (WinINET) and automatic configuration scripts (PAC) are not read.

  ```powershell
  $env:HTTPS_PROXY = "http://proxy.example.com:8080"
  evorag update check
  ```

- For proxies that need authentication, only Basic authentication written in the URL (`http://user:pass@proxy:8080`) is supported. **NTLM and other authentication methods are not supported**. In that case, update by hand (6.6).
- Anonymous calls to the GitHub API are rate limited (60 per hour). When the limit is hit, evorag shows when it is lifted and exits.
- On Linux, the OS certificates (such as `ca-certificates`) are needed. If none are found, evorag stops without connecting.
- Certificates are verified by the OS verifier. Depending on the OS settings, the OS may connect to the certificate authorities' revocation services (OCSP, CRL) or fetch intermediate certificates (for example on Windows; this does not follow `HTTPS_PROXY`). evorag cannot stop this. What is sent is information about GitHub's certificates, not your data. Whether a download is genuine is decided by the signature, so evorag does not rely on the result of this verification.

### 6.6 Updating by hand

Use these steps when `evorag update` cannot be used (no network access, a proxy that needs authentication, the CPU lacks a feature or there are no root certificates, and so on).

1. On another PC, for example, download the package of the new version and `SHA256SUMS`, `SHA256SUMS.minisig`, `release.json` and `release.json.minisig` from [Releases](https://github.com/evoref/evorag/releases), and verify them (6.1).
2. Quit evorag.
3. Rename the current executable (`evorag.exe` / `evorag`) to `evorag.prev` and put the new one in its place (do not delete `evorag.prev`; it is used to roll back).
4. Start the new version. A version that changes the data format backs up automatically at start and then migrates (the release notes say so). v0.5 imports the v0.4 data root into a new data root ([6.10](#610-if-you-are-updating-from-v04)). v0.6 backs up a v0.5 data root and then migrates it in place ([6.11](#611-if-you-are-updating-from-v05)).

To roll back by hand, quit evorag, delete the current executable and rename `evorag.prev` back to the original name. If the data has been migrated, restore the backup taken before the migration, as in 6.3.

```powershell
evorag backups list
evorag restore "<data root>\backups\pre-op\<date and time>"
```

### 6.7 If you are updating from v0.1

- **The reply model is recorded**: at the first start, the connected reply model is recorded for the data root. From then on, if llama-server runs a model that differs from the record, evorag does not open its screen; it shows the difference and what you can do (restart with the recorded model, switch with `evorag setup`, or try with another data root) and exits (exit code 6).
- **`/model` now only shows**: models are switched with `evorag setup`. `[[llm.chat.models]]` in the configuration is read and ignored, and you are told once (you can remove it unless you plan to go back to v0.1).
- **Embeddings and the reranker**: run `evorag setup` again and it finds the llama-servers on 8081 and 8082 and writes them to the configuration. Embeddings of v0.1 conversations are made in the background after the update (this can take a while depending on how much you have talked; meanwhile the status line shows "Recall: rebuilding N%", and searches use what has been made and shared characters).
- **Input before sending**: the search done ahead when input pauses sends text you have not sent to your own llama-server (4.4). To turn it off, use `retrieval.precompute = false`.
- **The index is rebuilt**: the lexical index of v0.1 is not used; it is rebuilt at the first start (the conversation data does not change).
- v0.1 and v0.2 do not have `evorag update`. Update to v0.3 by hand (6.6).

### 6.8 If you are updating from v0.3

- **The data format does not change**: a v0.3 data root opens as it is (only more observation fields are recorded).
- **Recall attaches more**: it attaches several relevant exchanges together, with the sentences around the ones that match your question (4.3). Because it attaches more, the reply can take a little longer to start when the prefetch misses.
- **Prefetch**: when input pauses, it has llama-server process the quotes it would attach ahead of time (4.4).
- **Fact extraction with a thinking model**: in v0.3, fact extraction stopped when the configuration had no setting to turn thinking off. v0.4 tries it in the model check. A model whose v0.3 check could not turn thinking off is checked again at the first start of v0.4 (in the background, about a minute).

### 6.9 Restoring from a backup

To put the database back to an earlier state (after a mistaken action, for example), quit evorag and then:

```powershell
evorag backups list
evorag restore "<data root>\backups\daily\<date>"
```

The database from before the restore is copied to `backups/pre-op/`, as before a migration (a database that cannot be read is moved to `broken/`).

### 6.10 If you are updating from v0.4

v0.5 rebuilds how evorag remembers things ([4.4](#44-background-work-and-work-done-ahead)). Because the storage format was reorganized, a v0.4 data root is not migrated in place; it is **imported into a new data root**. The way earlier conversations are found and attached is the same as in v0.4.

**Importing (evorag import-v04)**

- When the v0.5 `evorag` opens a v0.4 data root, it asks whether to import it into a new data root. Answer y to import; when it is done, evorag starts on the new data root. Any other answer exits without changing anything (exit code 2). `evorag sleep` asks the same. You can also import with `evorag import-v04` (`--from <old root>` names the data root to import; the default is the current data root).
- The import only reads the old root and never writes to it (except the lock files). After copying into the new root, it checks that the counts and hashes match and that the old root has not changed, then renames the old root to `<name>-v0.4-<time>` (the time is in UTC) in the same folder to keep it, and puts the new root under the original name. `storage.data_root` in the configuration is not changed.

  ```text
  %LOCALAPPDATA%\evorag\data                            ← the new root (v0.5)
  %LOCALAPPDATA%\evorag\data-v0.4-20261205T091500123Z   ← the old root (v0.4, kept as it is)
  ```

- **Copied**: conversations (sessions and turns), ratings, actions on recall, settings changed on the screen (such as the default answer style), model records, thresholds, and your actions on facts (forget, private, accept, revert, and the marks that keep a value from being learned again). **Not copied**: the facts, corrections, notes, embeddings, indexes and backups of v0.4. Facts and events, search keys, embeddings and indexes are made again from the conversations by the background work of the new root. Because llama-server is called for each segment, this takes a while when you have talked a lot (meanwhile the list in `/memory` looks empty or short). `evorag sleep` can finish it in the foreground. Values that were not current in v0.4 (values that had been replaced) do not become current again in the new root.
- Records left out of the copy (turns without a session, turns whose text does not match what was forgotten, and so on) are shown with their counts and reasons under the import record of `evorag doctor`.
- Of the values you made private in v0.4, the number that match no unit in the new root is shown at the top of the `/memory` list and in `evorag doctor`. If such a value is in the list, mark it private again with `/private`.
- If the import cannot be done, evorag shows the reason and what to do next, and exits without writing anything. Usually, start and quit the v0.4 evorag once, then import again (the last v0.4 session did not end properly, re-applying forgets is still pending, and so on). A data root used only by v0.3 or earlier must also be opened once with v0.4 first.
- If the import stops partway, the next `evorag import-v04` or the next start finishes or cleans it up. The old root is not deleted.
- On a v0.4 data root that has not been imported, `rebuild`, `repair`, `restore`, `backups purge` and recording models in `setup` do not run; they suggest `evorag import-v04` (`doctor`, `backups list` and `export` work read-only). Backups from v0.4 cannot be restored into a v0.5 data root.

**Disposing of the old root (evorag reset --old)**

- The old root still holds values forgotten and conversations of sessions deleted after the import. So before the first `/forget` and `/delete` after the import, you are asked to delete the old root. The choices are "delete the old root, then forget (delete)" (y) and "cancel" (Esc).
- When you no longer need it, `evorag reset --old` deletes the old root and its backups (including those in `storage.backup_dir`). It shows what will be deleted and how many values were forgotten after the import, and asks first (`--yes` skips the question). What is deleted cannot be restored, and even if you go back to v0.4, those conversations can no longer be opened.
- `evorag doctor` shows whether the old root is still kept or has been deleted.

**If you keep using the old root after the import**

- Conversations and actions in the old root opened with v0.4 after the import do not reach the v0.5 data root (and conversations in v0.5 do not reach the old root).
- If you only opened and looked at the old root with v0.4 (including `doctor`, `backups list` and `export`), the old root can be disposed of as usual.
- If you added records (conversations, actions, settings and so on) to the old root with v0.4, `evorag reset --old` and the disposal on the screen show how many lines were added and that they are deleted together with the old root, and delete it only when you type that number (`--yes` does not skip this). Just starting v0.4 can also add lines for settings or models. If there are backups newer than the import, it shows that they are deleted too. If the lines cannot be counted (a backup is newer than the old root itself or cannot be read, the old root was replaced with a copy from before the import, and so on), type `discard` instead of the number. If you went back to an earlier copy of the root and kept using it, records held only in a backup may not be in the number.
- Conversations and actions (instructions such as forget and private) can also be left only in the old root, for example when the database of the current data root was lost and rebuilt from a journal with damaged lines. Then it shows how many records there are, and deletes the old root only when you type that number (together with the added lines, if any; `--yes` does not skip this). To keep them, export them before the disposal with `evorag export <folder outside the old root> --data-root <old root>`.
- If the database of the old root is missing or damaged, you can dispose of it by typing `discard` only when the ID in the databases of the backups inside it or in `broken/`, or the conversations in its journal, show that it is the old root. It may hold conversations that are not in the current data root. It cannot be exported, and opening it with v0.4 makes a root with a new ID. To keep it, copy the whole folder elsewhere (the backups inside it may be restorable in that copy with `evorag restore` of v0.4).
- If the old root holds anything that evorag did not make (files you put there, or an export written into it), the disposal is refused and the names are shown, so that they are not deleted with it. Move them out of the old root and try again. Files added while the confirmation waits are not deleted either.
- The databases in the backups inside the old root (`backups/`) and in `broken/` are deleted together with it, even if they belong to another data root. If some belong to another data root or cannot be read, the confirmation shows how many. Copy the ones you need elsewhere first.
- If you move the old root elsewhere or delete it by hand and try again, it can be recorded as disposed of because it is not found. **The backups of the old root in `storage.backup_dir` are then deleted too.** To keep them, copy them from there to another place first. evorag shows how many there are and where, and asks about them separately (with `--yes` it only shows them; if one is newer than the import or cannot be read, it deletes nothing until you type `discard`).
- If the place of the old root is a link, it is not disposed of. Deleting the link does not delete the data it points to.
- If the old root cannot be disposed of, the reason and what to do next are shown. If another program has it open, close that program. If a database that was not closed properly cannot be copied, make more free space than the size of the database in the temporary folder (`TMP`, `TMPDIR`). If a different data root is there, opening it with v0.4 does not change that, so check what it holds. If that does not help and you have checked that you do not need that root, delete its folder by hand (or move it elsewhere if you need it) and try again; the disposal is then recorded and you can continue.
- To keep those records, export them to **a folder outside the old root** before the disposal. You can do this with the v0.5 evorag. You cannot export into a data root (the export would be deleted together with the root).

  ```powershell
  evorag export "D:\evorag-old-export" --data-root "<old root>"
  ```

  If the export is refused, open and close the old root once with the v0.4 evorag, then export again. `evorag update rollback` goes back to the v0.4 evorag (see "Going back to v0.4" below).
- To keep using the old root instead, discard the v0.5 root and import again (conversations held in v0.5 after the import are lost): delete the v0.5 data root with `evorag reset`, rename the old root folder back to its original name (the name before `-v0.4-<date>`), then run `evorag import-v04`. Do not use `evorag import-v04 --from <old root>` for this; it creates another new root in the place of the old root.

**Going back to v0.4 (evorag update rollback)**

- v0.4 cannot open a v0.5 data root, and since there was no in-place migration, there is no backup taken before a migration either. When you go back to v0.4 with `evorag update rollback`, it shows the path of the old root if it is still kept, and the command to open it with v0.4 (`evorag --data-root "<old root>"`).
- Conversations and actions after the import are not in the old root. Conversations and actions you add to the old root do not reach the v0.5 data root when you go back to v0.5, and they are deleted when you dispose of the old root with v0.5 (see "If you keep using the old root after the import" above).
- If the old root has been disposed of, v0.4 cannot open the conversations of that data root (they can be used with v0.5; go back to it with `evorag update apply`).
- v0.4 cannot read a version 2 configuration (below). The rollback also shows the path of the copy of the configuration before it was rewritten (`config.toml.bak-v1`); with v0.4, point `--config` at it.

  ```powershell
  evorag update rollback
  evorag --data-root "$env:LOCALAPPDATA\evorag\data-v0.4-20261205T091500123Z" --config "$env:LOCALAPPDATA\evorag\config\config.toml.bak-v1"
  ```

**Configuration version 2 and config.toml.bak-v1**

- v0.5 raises the configuration format version to 2 (so that v0.4 never has to read `[llm.memory]`). A configuration of v0.4 or earlier (`version = 1`) is rewritten after `evorag` has opened a v0.5 data root (including after finishing an import) and by `evorag setup`: only the `version` line is changed to `2`, and the original file is copied to `config.toml.bak-v1` (another name such as `config.toml.bak-v1.1` if that exists; both readable only by the owner). Comments and other lines are not changed.
- It is not rewritten when you decline the import, nor by other commands. If it cannot be rewritten (the configuration is a link, read-only, and so on), evorag warns and keeps going with the previous format.

**A server for segment calls ([llm.memory])**

- The llama-server used for segment calls ([4.4](#44-background-work-and-work-done-ahead)) can be separate from the reply (chat) server. Without it, the reply server and model are used (the default and the recommended setup). On a PC where the reply model is slow, you can write a llama-server with a faster model (suggested: Qwen3-4B-Instruct-2507). On a PC with little memory, loading another model can push out the reply model's cache, and the next reply may take longer to start.
- The keys are `url`, `model` (the model name in router mode), `api_key` / `api_key_env` and `request_extra`. If you write only `model`, without `url`, it is used as another model of the reply router.

  ```toml
  [llm.memory]
  url = "http://127.0.0.1:8083"
  api_key_env = "EVORAG_API_KEY"
  ```

- The model is recorded for the data root, matched against the record and checked, like the other roles. While it cannot be reached, differs from the record or fails the check, the reply server and model are used instead (the status line shows "memory: using chat"). `evorag setup` and `evorag doctor` show the state of the memory role.
- For a model whose thinking cannot be turned off through the request (`chat_template_kwargs`), start llama-server with `--reasoning-budget 0` (evorag tells you when the check finds this). From v0.6, such a model can also be used as a thinking-only model ([6.11](#611-if-you-are-updating-from-v05)).
- A separate server also needs a context of 5,632 tokens or more per slot ([3](#3-first-setup-evorag-setup)).

**evorag sleep**

- If you close evorag right after talking, background work (segment calls and so on) may not finish. `evorag sleep` runs the background work (re-applying forgets, embeddings, segment calls, derivation, indexes and backups) in the foreground, without waiting for idle time, until nothing is left.
- It shows the remaining count and the elapsed time of each step, one line at a time (no conversation text), and at the end shows the segments called, the ledgers made, the tokens generated and the time.
- It cannot be used while evorag (the screen) is running. Ctrl+C stops it within a second, and what has been written is kept (the next `evorag sleep` or the background work of the screen continues).
- On battery power, it asks whether to continue (`--yes` does not ask). It runs even with `memory.sleep_time = false`.
- Exit codes: 0 (nothing left), 1 (stopped, or some steps failed), 2 (the data root cannot be used), 3 (cannot connect to llama-server), 6 (the reply model differs from the record).

**evorag rebuild --ledgers, and the end of --facts**

- When you change the model for segment calls, the ledgers of earlier segments are not rebuilt automatically (new segments get ledgers from the new model). To rebuild the earlier segments with the current model as well, run `evorag rebuild --ledgers`.
- It shows the number of segments and an estimate of the time, and asks first (`--yes` skips the question); it then backs up, requests the calls, and exits (it does not contact llama-server). The calls are made by the background work the next time you open evorag, or by `evorag sleep`, and the previous ledgers are used until then. It cannot be used together with `--index`.
- `evorag rebuild --facts` of v0.4 and earlier is not accepted in v0.5 (it exits with exit code 1 without changing anything). Facts are no longer extracted again from the conversations; they are derived from the ledgers.

**The list of units in /memory**

- The list of facts in `/memory` is now the list of facts and events made from what you said (the list of units). Facts show the attribute, the value and marks (`[conflict]`, `[no longer current]`, `[planned]`, private marks, and the number of values in the replacement history); events are listed under the "Events" heading with their dates. Rows that changed since you last looked are marked.
- The numbers are still like `F1`, and `/memory accept`, `/memory history`, `/memory revert`, `/memory forgotten`, `/memory unblock`, `/forget` and `/private` are typed as before. `/memory history` and `/memory revert` work only on rows of fixed attributes (such as name or place of residence); free-text attributes and events have no replacement history.
- The top of the list shows when re-deriving is in progress, how many segments are not organized yet, that the old root is still kept, the number of imported private directives that match no unit, and so on.

**Long single inputs (pasting)**

- An input that arrives in one go (usually a paste), contains a line break and is longer than 400 characters is recorded as a range together with the message. Statements inside that range do not replace a value already remembered (it is kept as a conflicting value, marked `[conflict]`). For an attribute with no current value, it may still be learned.
- Text written in the external editor (Ctrl+E) and a draft restored at start are not treated this way. For a caveat on Windows terminals, see [8](#8-known-limitations).

### 6.11 If you are updating from v0.5

v0.6 uses the facts and events it remembers as clues to connect earlier conversations ([4.3](#43-recalling-earlier-conversations)), organizes what it remembers, and learns from how you use it ([4.4](#44-background-work-and-work-done-ahead)). The storage format moves to 0.6, but records are only added to, not rewritten, so a v0.5 data root is **migrated in place, without an import**.

**How to update**

- From v0.5.0, you can update with `evorag update apply` ([6.2](#62-updating-with-evorag-update)). From v0.4 or earlier, first update to v0.5.0 with `evorag update apply 0.5.0` (as in v0.5, the first start imports a v0.4 data root into a new data root; [6.10](#610-if-you-are-updating-from-v04)).
- `evorag update check` and `apply` in v0.5.0 show "Note: this version upgrades the data format to 0.5. If you go back to the current version (0.5.0) after the migration, the current version can only read the data". This is wrong (v0.5.0 takes the format it writes for the format of an older version). v0.5.0 can read and write a data root migrated by v0.6 (see "Going back to v0.5" below).
- The configuration format version stays at 2, and the file is not rewritten. v0.5 warns about the configuration keys added in v0.6 (`memory.*` and `[learning]`) and ignores them.

**Migration**

- The first time v0.6 opens the data root for writing (the screen, `evorag sleep` and so on), it backs up the database to `backups/pre-op/<date-time>-migrate-v0.6.0/` and then sets the format version to 0.6. Conversations, ledgers and records of your actions are not rewritten.
- If the backup cannot be made (for example, not enough free disk space), it does not migrate; it opens the data read-only and shows the reason. Free some space and start it again.
- After the migration, the background work derives the facts and events again and builds the search keys, the unit index, topic groups, alias keys and learning examples. Segment calls reuse the existing ledgers, so llama-server is not called again for them (topic headings are written during long idle times). Until this finishes, the topic table in `/memory` may look empty or short. `evorag sleep` finishes it in the foreground.
- From v0.6, segment calls use a new prompt variant. Existing ledgers are kept, and new segments are called with the new variant. To redo earlier segments with the new variant, run `evorag rebuild --ledgers` ("evorag rebuild --ledgers" in [6.10](#610-if-you-are-updating-from-v04)).

**Going back to v0.5 (evorag update rollback)**

- v0.5.0 can read and write a data root migrated by v0.6 as it is (`format.min_write` stays at 0.5). v0.5 skips and keeps the records added in v0.6 (topic groups, headings, alias keys, learning records). Pins from `/memory pin` have no effect in v0.5.
- If you use v0.5 and then come back to v0.6, v0.6 rebuilds the topic groups, alias keys and learning examples, and applies what you forgot while on v0.5 to the records added in v0.6 as well. Adopted learning (`/learned`) and pins are kept.
- To return to the state before the migration, restore the backup taken before it, in v0.5 (`evorag restore "<data root>\backups\pre-op\<date-time>-migrate-v0.6.0"`; conversations after the backup are added from the journal).

**Thinking-only models**

- v0.5 stopped segment calls with a model that cannot turn thinking off. v0.6 reads the text after the thinking and keeps calling. The thinking limit is `memory.reasoning_budget` (2,048 tokens by default, 0 to 16,384); 0 stops the calls, as in v0.5.
- A slot needs a context of 5,632 tokens plus the thinking limit ([3](#3-first-setup-evorag-setup)). If it is too small, `evorag doctor` shows the `-c` value to use.
- A segment that used up the limit on thinking is recorded as failed, and after three in a row segment calls stop (shown in the status line and by `evorag doctor`). Raising `memory.reasoning_budget` calls them again.
- Thinking makes calls slower, so putting a model that does not think in `[llm.memory]` makes segment calls faster ([6.10](#610-if-you-are-updating-from-v04)).

## 7. Troubleshooting

- First, run `evorag doctor`. It shows the state of the configuration, connection, model records and check results, data root, journal, indexes and backups, without changing anything.
- **Cannot connect to llama-server**: check that llama-server is running and that it matches `llm.chat.url` in `config.toml`, then run `evorag setup` again.
- **It does not start because of a "model that differs from the record" (exit code 6)**: restart llama-server with the recorded model, or switch with `evorag setup` (changing the embedding model rebuilds all embeddings, and changing the reranker recomputes the threshold).
- **Recall: simple / candidates only**: see the reason with `/memory` and `/model`, and set up the embedding server and the reranker with `evorag setup`. Reranker calibration runs in the background after it connects (about a minute).
- **"The data root (…) is in use by another evorag (pid …)"**: another evorag is using the same data root. Quit the evorag that was started first, then run it again.
- **`evorag update` cannot connect**: if you use a proxy, set `HTTPS_PROXY` ([6.5](#65-network-access-and-proxies)). If it still cannot connect, update by hand ([6.6](#66-updating-by-hand)).
- **An update stopped partway and `evorag.exe` is missing**: put it back as described in [6.4](#64-if-it-stops-partway).
- **Facts do not appear in `/memory`**: if the status line shows "left", background work has not finished. Leave evorag idle for a while (longer on battery). In v0.5, you can also quit evorag and finish it with `evorag sleep` ([6.10](#610-if-you-are-updating-from-v04)). Right after importing from v0.4, every conversation segment is called, which takes a while.
  - If the status line shows "Segment calls: stopped", the model fails the model check, so segment calls are stopped. See the reason in the model check of `evorag doctor`: the slot context is too small (`-c` divided by `-np` is less than 5,632; for a thinking-only model, that plus the thinking limit; [3](#3-first-setup-evorag-setup)), segments that used up the limit on thinking kept failing ([6.11](#611-if-you-are-updating-from-v05)), and so on. After fixing the llama-server arguments, run `evorag setup` to check the model again.
  - From v0.4, the check tries the setting that turns thinking off by itself (for a thinking model, `evorag doctor` says it adds the setting).
- **Replies take long to start**: a thinking model shows "Thinking" while it thinks. To turn thinking off, write the following in `config.toml` (from v0.4, the model check turns thinking off for helper calls by itself; to write it in the configuration, put the same under `[llm.chat.aux_request_extra]`).

  ```toml
  [llm.chat.request_extra]
  chat_template_kwargs = { enable_thinking = false }
  ```

- **The recall index**: if it is broken, it is rebuilt from the conversations at the next start (no conversation data is lost). You can also rebuild it with `evorag rebuild --index`.
- Report bugs in Issues, and vulnerabilities through the contact in `SECURITY.md`. **Do not paste conversation text or API keys into reports.**

## 8. Known limitations

- The supported operating systems are Windows 11 (x86_64) and Linux (x86_64). macOS will be released once a real machine is available for testing.
- Japanese input has been tested with the combinations listed in 1. On the legacy Windows console (conhost), the display may be garbled.
- Rewordings that share no characters at all become candidates through closeness of meaning, but often do not reach the reranker threshold and are not attached (they may appear as "possibly related records").
- There is no automatic update. evorag updates only when you run `evorag update`, and proxy authentication other than Basic in the URL (such as NTLM) is not supported (see 6).
- The data format may change until it is frozen in v0.7, and each version brings in the data of the version just before it. Do not skip versions when updating. v0.5 does not migrate a v0.4 data root in place; it imports it into a new data root ([6.10](#610-if-you-are-updating-from-v04)). v0.6 migrates a v0.5 data root in place ([6.11](#611-if-you-are-updating-from-v05)). The format is frozen, and compatibility of the data promised, from v0.7.
- **Without a reranker**: recall that uses what it remembers as clues, listing for count and list questions, and alias keys work only when a reranker is set up ([4.3](#43-recalling-earlier-conversations)).
- **Learning**: the stage that learns and reselects the segment call variant does not run in v0.6. Learning the words for question analysis is planned for v0.7.
- **Corrections in English**: after a correction of the form "X, not <old value>", forgetting the old value may also remove the row of the new value (planned to be fixed in v0.7).
- **Pasting in Windows terminals**: in Windows terminals, evorag cannot tell pasted text from typed text. So statements in a pasted document can be learned as if you had said them. A single input that contains a line break and is longer than 400 characters does not replace a current value ([6.10](#610-if-you-are-updating-from-v04)), but for an attribute with no current value it can still be learned. A document pasted inside the external editor, a paste left in a draft restored at start, and a paste of 400 characters or less or of a single line are not treated that way either.
- **Hearsay without brackets**: a value from a sentence about someone else without brackets or quotation marks (such as "my brother lives in Kobe") may be learned as your own value.
- **What forgetting does not reach**: `/forget` does not reach exported files, OS backups and snapshots, or llama-server's logs and in-memory cache (which can remain until llama-server is restarted) (see "What is and is not promised" on the confirmation screen). The value also remains in the old root from before the import and its backups until they are disposed of ([6.10](#610-if-you-are-updating-from-v04)). Different spellings (such as "5 kg" and "5kg", or hiragana and katakana) and rewordings are not treated as the same value, so they are not redacted and may be learned again.
- When the configuration file is rewritten (migrating an older version's configuration, or rewriting by `setup`), comments may be lost. The original file is kept as `config.toml.bak-*`.
- The external editor is started by splitting the value of `VISUAL` or `EDITOR` at spaces (for an editor whose path contains spaces, give a short path or a place that needs no quotes).

## 9. Uninstalling

1. Quit evorag.
2. Delete the extracted folder (on Linux, the executable you put in place).
3. To delete the data too, delete `%LOCALAPPDATA%\evorag\` on Windows, or `~/.config/evorag/`, `~/.local/share/evorag/` and `~/.local/state/evorag/` on Linux (all conversations, backups and settings are deleted; if needed, export them first with `evorag export`).
   - If the old root left after an import from v0.4 is still kept, delete it first with `evorag reset --old`. On Linux, the default old root (`~/.local/share/evorag-v0.4-<time>`) is outside the folders above.
   - If you moved the backups with `storage.backup_dir`, delete the backups there too (`evorag reset` below deletes only the backups of that data root).

**Deleting only the data root (evorag reset, v0.5)**: to delete the whole data root while keeping the executable and the configuration, quit evorag and run `evorag reset`. It shows what will be deleted (the database, the journal, and the number and location of backups), that this cannot be undone, and that copies may remain in OS backups and exported files, and asks first (`--yes` skips the question). The configuration (`config.toml`) and the state folder (logs and so on) are kept. At the next start, evorag begins with a new data root (the language of the system prompt is chosen again).

- If the old root left after an import is still kept, it shows its path and recommends deleting it first with `evorag reset --old` (once the current root is deleted, `--old` can no longer find it).
- If it stops partway, the next `evorag reset` (`evorag reset --old` for the old root) deletes the rest.
- Exit codes: 0 (deleted), 1 (you answered something other than y, the target does not meet the conditions, or some files could not be deleted), 2 (another evorag is using it).

## License

evorag is licensed under the Apache License 2.0 (`LICENSE`, `NOTICE`). The licenses of the open source software it contains are in `THIRD-PARTY-NOTICES.md`.
