//! `evorag sleep [--yes]` (07 §5、FR-319、04 §4 の「手動の実行」)。
//!
//! 開き方は TUI と同じ ([`super::open_core`])。開いたら、コアの前景の実行 (`Command::Sleep`) を流し、進み具合を
//! 1 行ずつ標準出力に書く (件数と時間だけ。本文と値は出さない、NFR-502)。
//!
//! **止める操作** (07 §5): Ctrl+C、Ctrl+Break と コンソールを閉じる (Windows の `CTRL_CLOSE_EVENT`、ログオフと
//! シャットダウン)、SIGINT・SIGTERM・SIGHUP (unix)。どれでも、データを失わない順で終える: (1) コアに中止の操作
//! (`Command::StopSleep`) を送り、飛んでいる裏の要求を 1 秒以内に止めさせる → (2) 手順が止めたところまでの台帳と
//! 結果を書き手でコミットし、前景の実行が終わりを知らせる → (3) コアを閉じて (書き手の待ち行列を書き切る)、データ根
//! のロックを放す → 1 で終わる。Windows のコンソールを閉じる操作は、OS が数秒しか待たない (tokio は知らせの
//! スレッドを返さずに待たせるので、その間はプロセスが続く) ので、(1)〜(3) のほかの仕事をしない。コンソールが
//! 無くなった後に書いても失敗を無視する (`println!` は書けないと panic するので使わない)。
//!
//! **2 回目の止める操作** (07 §5、v0.6、#339): 止めている間に 2 回目を受けたら、書き終えを待たずに直ちに 1 で終える。
//! コアを閉じずに終えるが、書きかけのコミットとジャーナルの行は、強制終了と同じく次に開いたときに捨てるか当て直す
//! (03 §8)。データ根のロックは OS のロックなので、プロセスが終われば外れる (03 §9)。

use std::io::Write;
use std::process::ExitCode;

use evorag_tui::catalog::Catalog;
use evorag_types::MessageKey;
use evorag_types::api::{Command, Event, MemoryState, SleepOutcome, SleepStep, SleepSummary};
use tokio::sync::mpsc;

use crate::Opened;

/// 標準出力に 1 行書く (書けなくても止めない)。
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// 標準エラーに 1 行書く (書けなくても止めない)。
fn warn(line: &str) {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{line}");
    let _ = err.flush();
}

/// 経過の時間 (`1:05`・`1:02:03`)。
fn clock(ms: u64) -> String {
    let s = ms / 1_000;
    let (h, m, s) = (s / 3_600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn step_key(step: SleepStep) -> MessageKey {
    match step {
        SleepStep::Probe => MessageKey::CliSleepStepProbe,
        SleepStep::Calibrate => MessageKey::CliSleepStepCalibrate,
        SleepStep::Forget => MessageKey::CliSleepStepForget,
        SleepStep::Embed => MessageKey::CliSleepStepEmbed,
        SleepStep::Ledgers => MessageKey::CliSleepStepLedgers,
        SleepStep::Derive => MessageKey::CliSleepStepDerive,
        SleepStep::Index => MessageKey::CliSleepStepIndex,
        SleepStep::Profile => MessageKey::CliSleepStepProfile,
        SleepStep::Cleanup => MessageKey::CliSleepStepCleanup,
        SleepStep::Backup => MessageKey::CliSleepStepBackup,
        // 新しい版の手順 (`SleepStep` は足すことがある)。
        _ => MessageKey::CliSleepStepOther,
    }
}

/// 進み具合の 1 行 (07 §5: 手順ごとの残りの件数と経過の時間)。
pub(crate) fn progress_line(
    catalog: &Catalog,
    step: SleepStep,
    remaining: Option<u64>,
    steps: u32,
    elapsed_ms: u64,
) -> String {
    let name = catalog.key(step_key(step));
    let elapsed = clock(elapsed_ms);
    let steps = steps.to_string();
    match remaining {
        Some(n) => catalog.with(
            MessageKey::CliSleepProgressCount,
            &[
                ("elapsed", &elapsed),
                ("step", &name),
                ("count", &n.to_string()),
                ("steps", &steps),
            ],
        ),
        None => catalog.with(
            MessageKey::CliSleepProgress,
            &[("elapsed", &elapsed), ("step", &name), ("steps", &steps)],
        ),
    }
}

/// 終えたときのまとめの行 (07 §5: 区切りの数・作った台帳の数・生成トークン数・時間と、残り)。
pub(crate) fn summary_lines(catalog: &Catalog, s: &SleepSummary) -> Vec<String> {
    let key = match s.outcome {
        SleepOutcome::Done => MessageKey::CliSleepDone,
        SleepOutcome::Stopped => MessageKey::CliSleepStopped,
        SleepOutcome::LowSpace => MessageKey::CliSleepLowSpace,
        SleepOutcome::Failed => MessageKey::CliSleepFailed,
    };
    let mut out = vec![catalog.with(
        key,
        &[
            ("segments", &s.segments.to_string()),
            ("ledgers", &s.ledgers.to_string()),
            ("tokens", &s.output_tokens.to_string()),
            ("elapsed", &clock(s.elapsed_ms)),
        ],
    )];
    if !s.remaining.is_empty() {
        let sep = catalog.key(MessageKey::UiSepComma);
        let steps: Vec<String> = s
            .remaining
            .iter()
            .map(|&st| catalog.key(step_key(st)))
            .collect();
        out.push(catalog.with(
            MessageKey::CliSleepRemaining,
            &[("steps", &steps.join(&sep))],
        ));
    }
    // 呼ぶのをやめた区切り (v0.6、07 §5): この実行で `failed` になった区切りの数を理由ごとに示す。
    if !s.failed.is_empty() {
        out.push(catalog.with(
            MessageKey::CliSleepFailedSegments,
            &[("items", &crate::doctor::failed_items(catalog, &s.failed))],
        ));
    }
    if let Some(n) = s.remaining_segments.filter(|n| *n > 0) {
        out.push(catalog.with(
            MessageKey::CliSleepRemainingSegments,
            &[("count", &n.to_string())],
        ));
    }
    match s.memory {
        MemoryState::Stopped => out.push(catalog.key(MessageKey::CliSleepMemoryStopped)),
        _ if s.remaining_segments.is_none() && s.remaining.contains(&SleepStep::Probe) => {
            out.push(catalog.key(MessageKey::CliSleepMemoryPending));
        }
        _ => {}
    }
    if s.outcome != SleepOutcome::Done {
        out.push(catalog.key(MessageKey::CliSleepContinueLater));
    }
    out
}

/// 止める操作を待ち受け、受けたら `tx` に送る (待ち受けを作れなければ、その理由)。
#[cfg(unix)]
fn listen(tx: &mpsc::UnboundedSender<()>) -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    // Ctrl+C (SIGINT)・SIGTERM・端末を閉じた (SIGHUP)。
    for kind in [
        SignalKind::interrupt(),
        SignalKind::terminate(),
        SignalKind::hangup(),
    ] {
        let mut s = signal(kind)?;
        let tx = tx.clone();
        tokio::spawn(async move {
            while s.recv().await.is_some() {
                if tx.send(()).is_err() {
                    break;
                }
            }
        });
    }
    Ok(())
}

/// 止める操作を待ち受け、受けたら `tx` に送る (待ち受けを作れなければ、その理由)。
#[cfg(windows)]
fn listen(tx: &mpsc::UnboundedSender<()>) -> std::io::Result<()> {
    use tokio::signal::windows;
    macro_rules! forward {
        ($make:expr) => {{
            let mut s = $make?;
            let tx = tx.clone();
            tokio::spawn(async move {
                while s.recv().await.is_some() {
                    if tx.send(()).is_err() {
                        break;
                    }
                }
            });
        }};
    }
    forward!(windows::ctrl_c());
    forward!(windows::ctrl_break());
    // 閉じる・ログオフ・シャットダウンは、知らせを返すとすぐにプロセスが終わるので、tokio は知らせのスレッドを
    // 返さずに待たせる (OS の猶予の数秒の間に、下の順で終える)。
    forward!(windows::ctrl_close());
    forward!(windows::ctrl_logoff());
    forward!(windows::ctrl_shutdown());
    Ok(())
}

/// 前景の実行の終わり方。
#[derive(Debug)]
enum Driven {
    /// 前景の実行が終わりを知らせた。
    Finished(SleepSummary),
    /// コアのイベントが途切れた。
    Closed,
    /// 止めている間に 2 回目の止める操作を受けた (書き終えを待たずに終える、07 §5)。
    Abandoned,
}

/// 前景の実行を流し、終わり方を返す。`send` はコアへ命令を送る。止める操作 (`stops`) を受けたら、中止の操作を
/// 送って終わりを待つ。止めている間に 2 回目を受けたら、待たずに返す。
async fn drive(
    catalog: &Catalog,
    send: impl Fn(Command),
    events: &mut mpsc::UnboundedReceiver<Event>,
    stops: &mut mpsc::UnboundedReceiver<()>,
) -> Driven {
    say(&catalog.key(MessageKey::CliSleepStarted));
    send(Command::Sleep);
    let mut stopping = false;
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Some(Event::SleepProgress { step, remaining, steps, elapsed_ms }) => {
                    say(&progress_line(catalog, step, remaining, steps, elapsed_ms));
                }
                Some(Event::SleepFinished { summary }) => return Driven::Finished(summary),
                Some(Event::BackgroundPaused { reason }) => warn(&catalog.message(&reason)),
                Some(_) => {}
                None => return Driven::Closed,
            },
            Some(()) = stops.recv() => {
                if stopping {
                    return Driven::Abandoned;
                }
                stopping = true;
                // (1) 飛んでいる要求を止めさせる。(2) 書き終えたものは、手順がコミットしてから終わりを知らせる。
                send(Command::StopSleep);
                warn(&catalog.key(MessageKey::CliSleepStopping));
            }
        }
    }
}

/// `evorag sleep [--yes]`。`open` は TUI と同じ開き方 ([`super::open_core`])。
pub(crate) fn run(
    catalog: &Catalog,
    rt: &tokio::runtime::Runtime,
    yes: bool,
    open: impl FnOnce() -> Result<Opened, ExitCode>,
) -> ExitCode {
    // 電池で動いているときは、示して尋ねる (`memory.on_battery` が stop でも、利用者が打ったので尋ねて動かす。
    // `--yes` で尋ねない)。データ根を開く前に尋ね、断られたら何も変えずに 1 で終わる (07 §5)。
    if !yes
        && evorag_core::power::system() == evorag_core::power::Power::Battery
        && !crate::ask_yes(&catalog.key(MessageKey::CliSleepAskBattery))
    {
        warn(&catalog.key(MessageKey::CliSleepDeclined));
        return ExitCode::from(1);
    }
    let Opened {
        core,
        mut events,
        report,
        update_notices,
    } = match open() {
        Ok(o) => o,
        Err(code) => return code,
    };
    for n in update_notices {
        warn(&n);
    }
    for w in &report.location_warnings {
        warn(&catalog.with(MessageKey::CliLocationWarning, &[("detail", w)]));
    }
    let driven = rt.block_on(async {
        let (tx, mut stops) = mpsc::unbounded_channel();
        // 待ち受けを作れなくても流す (止める操作は OS の既定でプロセスを終える。強制終了でも会話と台帳を失わない)。
        let _ = listen(&tx);
        drop(tx);
        let driven = drive(catalog, |c| core.command(c), &mut events, &mut stops).await;
        if !matches!(driven, Driven::Abandoned) {
            // (3) 書き手の待ち行列を書き切り、データ根のロックを放す。
            core.shutdown().await;
        }
        driven
    });
    let summary = match driven {
        Driven::Finished(summary) => summary,
        Driven::Closed => return ExitCode::from(1),
        // 書き終えを待たずに直ちに終える。コアと実行時を落とすと書き手と裏の仕事を待つので、落とさずに終える
        // (書きかけのものは次に開いたときに捨てるか当て直す、03 §8)。
        Driven::Abandoned => std::process::exit(1),
    };
    for l in summary_lines(catalog, &summary) {
        say(&l);
    }
    ExitCode::from(summary.exit_code())
}

#[cfg(test)]
mod tests {
    use super::*;
    use evorag_tui::catalog::Language;

    fn summary(outcome: SleepOutcome) -> SleepSummary {
        SleepSummary {
            outcome,
            segments: 3,
            ledgers: 2,
            output_tokens: 1_234,
            elapsed_ms: 65_000,
            remaining: Vec::new(),
            remaining_segments: Some(0),
            memory: MemoryState::SameAsChat,
            failed: Vec::new(),
        }
    }

    /// 進み具合とまとめの行は件数と時間だけで、どの言語でも文言がある (07 §5)。
    #[test]
    fn progress_and_summary_lines_carry_counts_and_time() {
        for lang in Language::ALL {
            let c = Catalog::new(lang);
            let l = progress_line(&c, SleepStep::Ledgers, Some(5), 4, 3_723_000);
            assert!(
                l.contains("1:02:03") && l.contains('5') && l.contains('4'),
                "{l}"
            );
            let l = progress_line(&c, SleepStep::Derive, None, 2, 9_000);
            assert!(l.contains("0:09"), "{l}");
            let done = summary_lines(&c, &summary(SleepOutcome::Done));
            assert_eq!(done.len(), 1, "{done:?}");
            assert!(
                done[0].contains("1234") && done[0].contains("1:05"),
                "{done:?}"
            );
            let mut stopped = summary(SleepOutcome::Stopped);
            stopped.remaining = vec![SleepStep::Ledgers, SleepStep::Derive];
            stopped.remaining_segments = Some(2);
            let lines = summary_lines(&c, &stopped);
            assert_eq!(lines.len(), 4, "{lines:?}");
        }
    }

    /// 呼ぶのをやめた区切りしか残っていなければ 0 で終え、まとめに理由ごとの数と `evorag doctor` を添える (v0.6、
    /// 07 §5 の「呼ぶのをやめた区切り」)。
    ///
    /// verifies: 07 §5 (`evorag sleep` の「呼ぶのをやめた区切り」)
    #[test]
    fn failed_segments_are_summed_up_by_reason() {
        for lang in Language::ALL {
            let c = Catalog::new(lang);
            let mut done = summary(SleepOutcome::Done);
            done.failed = vec![
                ("thinking_exhausted".to_owned(), 2),
                ("unsendable".to_owned(), 1),
            ];
            assert_eq!(done.exit_code(), 0);
            let lines = summary_lines(&c, &done);
            assert_eq!(lines.len(), 2, "{lines:?}");
            assert!(
                lines[1].contains(&format!(
                    "{} 2",
                    c.key(MessageKey::FailedReasonThinkingExhausted)
                )) && lines[1].contains("evorag doctor"),
                "{lines:?}"
            );
        }
    }

    /// 止める操作を 1 回受けたら中止の操作を送って終わりを待ち、止めている間に 2 回目を受けたら待たずに返す。
    ///
    /// verifies: 07 §5 (2 回目の Ctrl+C で直ちに終える、#339), AC-FR-319-1 (Ctrl+C で止めて書き終えたものを残す)
    #[tokio::test]
    async fn a_second_stop_abandons_without_waiting() {
        let c = Catalog::new(Language::Ja);

        // 1 回目だけなら、コアが終わりを知らせるまで待ち、まとめを返す (中止の操作を受けたコアが終わりを知らせる)。
        let sent = std::sync::Mutex::new(Vec::new());
        let (etx, mut events) = mpsc::unbounded_channel();
        let (stx, mut stops) = mpsc::unbounded_channel();
        stx.send(()).unwrap();
        let send = |cmd: Command| {
            if cmd == Command::StopSleep {
                let _ = etx.send(Event::SleepFinished {
                    summary: summary(SleepOutcome::Stopped),
                });
            }
            sent.lock().unwrap().push(cmd);
        };
        let driven = drive(&c, send, &mut events, &mut stops).await;
        assert!(
            matches!(&driven, Driven::Finished(s) if s.outcome == SleepOutcome::Stopped),
            "{driven:?}"
        );
        assert_eq!(
            *sent.lock().unwrap(),
            vec![Command::Sleep, Command::StopSleep]
        );

        // 止めている間に 2 回目を受けたら、終わりの知らせを待たずに返す。中止の操作は 1 度だけ送る。
        let sent = std::sync::Mutex::new(Vec::new());
        let (_etx, mut events) = mpsc::unbounded_channel();
        let (stx, mut stops) = mpsc::unbounded_channel();
        stx.send(()).unwrap();
        stx.send(()).unwrap();
        let send = |cmd: Command| sent.lock().unwrap().push(cmd);
        let driven = drive(&c, send, &mut events, &mut stops).await;
        assert!(matches!(driven, Driven::Abandoned), "{driven:?}");
        assert_eq!(
            *sent.lock().unwrap(),
            vec![Command::Sleep, Command::StopSleep]
        );
    }

    /// 1 回目を受けたら、もう一度で待たずに終えることを示す (07 §5)。
    #[test]
    fn the_stopping_line_tells_a_second_press_quits() {
        let c = Catalog::new(Language::Ja);
        assert!(
            c.key(MessageKey::CliSleepStopping)
                .contains("もう一度 Ctrl+C で、待たずに終えます"),
        );
    }

    #[test]
    fn exit_codes_follow_07_5() {
        assert_eq!(summary(SleepOutcome::Done).exit_code(), 0);
        for o in [
            SleepOutcome::Stopped,
            SleepOutcome::Failed,
            SleepOutcome::LowSpace,
        ] {
            assert_eq!(summary(o).exit_code(), 1);
        }
    }
}
