# Performance

TrayHawk is meant to sit in the tray all day, so it has to be cheap while your Claude Code sessions work. Up to and including
0.3.1 it was not: the numbers on this page came from the small demo data, and with a lot of real data it used many times more.
The numbers below come from real data.

## On real data

Measured on 27 December 2026. Versions 0.3.1 and 0.3.2 ran at the same time on the same PC, over the same live transcripts, for 330
seconds. "Monthly sum off" means `show_account_cost` set to `false` ([config.md](config.md)); it is on by default.

| | 0.3.1 | 0.3.2 | 0.3.2, monthly sum off |
| --- | --- | --- | --- |
| CPU, share of one core, in the tray | 8.7% | 0.6% | 0.7% |
| CPU, share of one core, window visible | 10.5% | 1.9% | 1.8% |
| Private memory, in the tray | 136.7 MB | 27.4 MB | 12.8 MB |
| Private memory, window visible | 144.4 MB | 39.2 MB | 24.9 MB |

"In the tray" means started with `--tray`, the window never opened. When you close the window, the memory stays about as high as with
the window visible: 23.4 MB and 0.5% of one core with the monthly sum off, in a separate run of 120 seconds.

The data: about 15,000 transcripts (73 GB) and 73 sessions in the last 3 days. During 200 seconds of the
measurement 10 transcripts grew 51 times. In single minutes 0.3.2 used 0.2 to 0.9% in the tray and 1.2 to 2.4% with the
window visible, 0.3.1 used 7.9 to 9.5% and 9.2 to 11.2%.

The numbers depend on your data:

- **CPU of 0.3.1** depends on how many agent transcripts belong to sessions that worked in the last hour. In a quieter hour of the same
  day it used 3.9% in the tray and 5.1% with the window visible, an earlier build of 0.3.2 with the monthly sum off 0.5% and 1.6%.
- **Memory of 0.3.1** depends on the size of the transcripts of the open session. In that quieter hour it was 71 and 79 MB.
- **Memory of 0.3.2** depends on the number of requests in the month while the monthly sum is on: TrayHawk remembers each
  one, so that none counts twice. Here there were about 385,000.

A copy of the folders with made-up names and content (815 agent transcripts in 13 sessions of the last hour, ten sessions that add
a line every ten seconds, monthly sum on) gave, again over 330 seconds, 6.0% for 0.3.1 and 0.5% for 0.3.2 in the tray, 7.6% and 1.8%
with the window visible.

### Why it was slow

Every two seconds TrayHawk opened every agent transcript of every session of the last hour only to ask when it last
changed. In a measurement of the single parts that was 7.9 of the 13.0% of one core its main thread needed; most of the rest went
into listing all project folders every second. Now Windows reports which files change, and only those are read. As a safety net
TrayHawk asks the main transcript and the newest agent of each recent session every five seconds, and lists the project folders and
the agents of recent sessions once a minute, the agents of older sessions every ten minutes.

### After a start

The sessions show in the first seconds. Tokens and prices follow once the transcripts they need have been read: after each start,
when a new month begins and when `show_account_cost` is switched.

| | read | CPU time | highest private memory |
| --- | --- | --- | --- |
| 0.3.1 | 44.7 GB | 146 s | 183 MB |
| 0.3.2 | 44.7 GB | 145 s | 66 MB |
| 0.3.2, monthly sum off | 18.8 GB | 64 s | 63 MB |

This is a very large amount of data. The time grows with the size of the transcripts, about 0.3 GB per second here.

## On the demo data

`trayhawk.exe --demo` (3 made-up accounts, 24 sessions), 0.3.2, 330 seconds: 0.1% of one core and 2.5 MB of private memory in
the tray when the window was never opened, 1.4% and 10.5 MB with the window visible.

0.4.0 next to 0.3.3, both with the window visible for 90 seconds on 29 December 2026: 10.5 and 10.4 MB of private memory, 1.0% and
1.4% of one core. A hidden test draws 500 sessions: a frame after switching the look or typing a letter takes 7 to 15 ms of
processor time.

## Size

In 0.7.0 `trayhawk.exe` is 2.89 MB (2,889,216 bytes) and `trayhawk-cli.exe` 0.73 MB (726,016 bytes). In 0.4.0 `trayhawk.exe` had
2,542,592 bytes and in 0.3.3 2,024,448: half of that difference is the hawk, drawn for each display scale. Both have the C
runtime linked in, so they need no Visual C++ Redistributable.

## What was measured

- Machine: Intel Core i7-10700F, 2.90 GHz, Windows 11 (build 26300), with a virus scanner that checks opened files and with
  other programs keeping the processor busy.
- CPU is the kernel plus user time of the process divided by the measured time. Memory is read at the end. The measurement
  began 7 minutes after the start on the real data (6 minutes in the quieter hour, 3.5 minutes in the run with the closed window),
  one minute after it on the copy and the demo.
- The measured copies ran on a separate Windows desktop, so that they did not disturb the one in use. There the tray icon
  cannot be added; the program tries it again every second, so that is part of the numbers.
- Memory and sizes on this page are decimal: 1 MB = 1,000,000 bytes, 1 kB = 1,000 bytes.
- `tests/load.rs` keeps it that way: 12 sessions with 1,800 agent transcripts, somebody who keeps writing to them, and at
  most 1% of one core for the scanning. The code of 0.3.1 needs 9.1% there, 0.3.2 between 0.1 and 0.3%.

## Check it yourself

1. Start TrayHawk and wait until the sessions show their tokens. Close the window (it stays in the tray).
2. Read the numbers twice, 60 seconds apart, in PowerShell:

   ```powershell
   Get-Process trayhawk | Select-Object Name, @{n='PrivateMB';e={[math]::Round($_.PrivateMemorySize64/1e6,1)}}, CPU
   ```

   The CPU share is `(CPU_second - CPU_first) / 60 * 100` percent of one core.
3. `trayhawk.exe --benchmark` times the single parts without drawing anything: the first count of tokens and prices, a
   later one, a listing of every folder, and one round of the sessions and the open timeline, for example
   `accounts 3, sessions in 3 days 24, first timeline load 479µs, one round 973.25µs (once per second = 0.10 % of one core)`. Add
   `--config <file>` to use another settings file.

   The other lines name your accounts, their cost this month and the title of the newest session with an image. Remove them
   before you paste the output into a public issue.
