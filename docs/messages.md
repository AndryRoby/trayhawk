# Messages to a session

The quiet line under the steps, **Write to this session**, hands a sentence to the session you have open. Click it or press
Enter, write, press Enter again. The message stands among the steps with a line that says when it comes. As long as it waits you can
take it back with **Cancel**.

## When a message comes

| The session | Enter | Send now (Ctrl+Enter) |
| --- | --- | --- |
| was started by a script (`claude -p`) | after its next step, or before it stops | at once: it is interrupted and goes on with the message |
| is open in a terminal | after its next step | not offered. Press Esc in the terminal and write there |
| is open in the Claude app | after its next step, or in the file of `app_messages_file` | not offered. The app has its own Send now |
| is held by another program (VS Code, an SDK, Claude Code's background sessions) | after its next step | not offered |
| has ended | it is woken with the message (`claude -p --resume`) | not needed |

"After its next step" needs a hook in the account the session runs on. Without it the message comes only when the session has
ended, and the line under the message says so. **Turn on messages…** next to it, or **Messages to working sessions** in the tray menu,
adds the hook: TrayHawk shows the exact change, asks, makes a backup and writes only its own entry. The same item in the
tray menu takes it out again.

By hand, in `settings.json` of the account, for each of the events `PostToolUse`, `PostToolUseFailure` and `Stop`:

```json
{ "hooks": [{ "type": "command", "command": "C:\\TrayHawk\\trayhawk-cli.exe", "args": ["message"], "timeout": 10 }] }
```

## What Send now does

Claude Code on Windows has no way to interrupt a `claude -p` run from outside. So TrayHawk

1. reads how the process was started: its options, its folder and its environment, and makes sure that no other process has the
   session, so that it can be started again;
2. takes all messages that wait for the session, so that the hook cannot hand them over too;
3. ends the process of the session, and stops the step it was at together with everything that step had started (a build, a
   test);
4. waits until no process holds the session, and starts `claude -p --resume <session>` with the messages, with the same options, in
   the same folder and with the same environment. No window opens.

Claude gets your words first, and in brackets after them that its step was interrupted. If a step of 1 or 2 fails, nothing is
ended and the message waits as before, with the reason next to it.

Good to know:

- What the session was doing is cut off in the middle: an answer that was being written is lost, and the agents it had started, also
  those of a workflow, end with it. The line above the button says so, with the number of agents that work right now. Like in the terminal, it then goes on from what stands in its transcript.
- Send now a second time, before the session has read the first message: both messages go with the second one, in their order.
- The commands that were stopped are named to Claude, so that it can run them again. A command may have done a part of its work.
- What the session had started in the background before (`run_in_background`) goes on, and so does everything the session did
  not start. Claude is told what still runs, but it is no longer told when that ends.
- Which command belongs to the step is read from the transcript: a call without a result is the one that was cut off. A program
  TrayHawk cannot place is left alone and named as still running.
- A session started with an option TrayHawk does not know, or with one that cannot be repeated (`--no-session-persistence`,
  `--worktree`), is not interrupted. The line says so.
- `--output-format`, `--json-schema` and `--include-partial-messages` are not given again: the continued session prints plain text.
- If the session cannot be started again, the line under the message says that it stands still. The next message wakes it.
- The environment goes from the old process into the new one. It is not written anywhere and not shown. The options are kept with
  the messages for 30 days, as they were given, also a key in `--mcp-config` or `--settings`: when the session is woken later, it has
  the same permissions and no others.

## For scripts that start sessions

A process ended by Send now has the exit code **98**. The session is not over then: it goes on, started by TrayHawk. A script that waits for
`claude -p` should neither start it again nor count it as failed:

```bash
claude -p "$task" > "$log" 2>&1
code=$?
if [ "$code" = 98 ]; then
  echo "The session goes on in TrayHawk."
fi
```

What the continued session prints at the end is kept for 30 days in `%USERPROFILE%\.trayhawk\messages\<session>\<number>.log`.

Two programs must never run the same session: both would write into one transcript. Before a script resumes a session it can
look into `<account folder>\sessions`: Claude Code keeps a file `<process number>.json` with the `sessionId` there for each running
process. While TrayHawk hands over a message, a file `<number>.taken` stands in `%USERPROFILE%\.trayhawk\messages\<session>`.
