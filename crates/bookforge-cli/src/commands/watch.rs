//! `bookforge watch` — a live terminal dashboard for a translation job.
//!
//! Unlike `translate --ui tui` (which attaches to a run in this process), this
//! follows a job that may be running in another process — or already finished —
//! by tailing its `events.jsonl` log and folding it into the shared
//! [`bookforge_core::RunState`]. With no job id it shows a picker over recent
//! jobs. Pressing `r` marks failed/needs-review segments for retry.

use std::{path::Path, time::Duration};

use anyhow::Result;
use bookforge_core::ControlCommand;
use bookforge_store::{JobStore, RetryScope};

use crate::eventlog::{EventLogTailer, events_path_for};
use crate::tui::{JobPickerEntry, TuiAction, TuiApp, TuiMode, pick_job};

#[derive(Debug, clap::Args)]
pub struct WatchArgs {
    /// Job id to watch. Omit to pick from a list of recent jobs.
    pub job_id: Option<String>,

    /// Refresh interval in milliseconds.
    #[arg(long, default_value_t = 150)]
    pub refresh_ms: u64,
}

pub async fn run(args: WatchArgs) -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        anyhow::bail!(
            "`bookforge watch` needs an interactive terminal; run it directly in a TTY \
             (use `bookforge status <job>` or `bookforge tail <job>` for non-interactive output)"
        );
    }

    let store = JobStore::open_default()?;

    let job_id = match args.job_id {
        Some(id) => id,
        None => {
            let entries = job_picker_entries(&store)?;
            if entries.is_empty() {
                println!("No jobs found in {}.", store.path().display());
                return Ok(());
            }
            match pick_job(entries)? {
                Some(id) => id,
                None => return Ok(()),
            }
        }
    };

    let job = store.get_job(&job_id)?;
    let events_path = events_path_for(job.as_ref(), &job_id);
    if job.is_none() && !events_path.exists() {
        anyhow::bail!(
            "no job '{job_id}' in {} and no event log at {}",
            store.path().display(),
            events_path.display()
        );
    }

    let refresh = Duration::from_millis(
        args.refresh_ms
            .clamp(crate::commands::MIN_REFRESH_MS, 5_000),
    );
    watch_job(&store, &job_id, &events_path, refresh).await
}

fn job_picker_entries(store: &JobStore) -> Result<Vec<JobPickerEntry>> {
    Ok(store
        .list_job_summaries()?
        .into_iter()
        .map(|(job, summary)| {
            let done = summary.succeeded + summary.cached + summary.needs_review + summary.failed;
            JobPickerEntry {
                line: format!(
                    "{:<26} {:<13} {:>4}/{:<4}  ⚠{:<3} ✗{:<3}  {}/{}",
                    job.id,
                    summary.status,
                    done,
                    summary.total_segments,
                    summary.needs_review,
                    summary.failed,
                    job.provider,
                    job.model,
                ),
                id: job.id,
            }
        })
        .collect())
}

async fn watch_job(store: &JobStore, job_id: &str, path: &Path, refresh: Duration) -> Result<()> {
    let mut app = TuiApp::new(TuiMode::Watch)?;
    let result = drive_watch(&mut app, store, job_id, path, refresh).await;
    let restore = app.restore();
    result.and(restore)
}

async fn drive_watch(
    app: &mut TuiApp,
    store: &JobStore,
    job_id: &str,
    path: &Path,
    refresh: Duration,
) -> Result<()> {
    let mut tailer = EventLogTailer::new(path.to_path_buf());
    let mut tick = tokio::time::interval(refresh);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut reported_invalid_lines = 0usize;

    // Show the current state immediately, before waiting on the first tick.
    for event in tailer.poll()? {
        app.fold(&event);
    }
    report_invalid_lines(&tailer, &mut reported_invalid_lines, app);
    app.draw()?;

    loop {
        tick.tick().await;
        for event in tailer.poll()? {
            app.fold(&event);
        }
        report_invalid_lines(&tailer, &mut reported_invalid_lines, app);
        if app.pump_input()? {
            break;
        }
        for action in app.take_actions() {
            match action {
                TuiAction::RetryFlagged => match store.get_job(job_id) {
                    Ok(Some(job)) => match super::workflow::ensure_transition(
                        job_id,
                        &job.job_status(),
                        super::workflow::JobAction::QueueRetry,
                    ) {
                        Ok(_) => match store.retry_segments(job_id, RetryScope::All) {
                            Ok(0) => app
                                .set_status("no failed/needs-review segments to retry".to_string()),
                            Ok(n) => app.set_status(format!(
                                "marked {n} segment(s) for retry — run: bookforge resume {job_id}"
                            )),
                            Err(err) => app.set_status(format!("retry failed: {err}")),
                        },
                        Err(err) => app.set_status(format!("retry failed: {err}")),
                    },
                    Ok(None) => {
                        app.set_status(format!("retry failed: job '{job_id}' was not found"))
                    }
                    Err(err) => app.set_status(format!("retry failed: {err}")),
                },
                TuiAction::PauseJob => match store.get_job(job_id) {
                    Ok(Some(job)) => match super::workflow::ensure_transition(
                        job_id,
                        &job.job_status(),
                        super::workflow::JobAction::ControlSignal,
                    ) {
                        Ok(_) => {
                            match crate::control::request_job_control(job_id, ControlCommand::Pause)
                            {
                                Ok(_) => app.set_status("pause requested".to_string()),
                                Err(err) => app.set_status(format!("pause failed: {err}")),
                            }
                        }
                        Err(err) => app.set_status(format!("pause failed: {err}")),
                    },
                    Ok(None) => {
                        app.set_status(format!("pause failed: job '{job_id}' was not found"))
                    }
                    Err(err) => app.set_status(format!("pause failed: {err}")),
                },
                TuiAction::ResumeJob => {
                    match crate::control::request_job_control(job_id, ControlCommand::Resume) {
                        Ok(_) => app.set_status("resume requested".to_string()),
                        Err(err) => app.set_status(format!("resume failed: {err}")),
                    }
                }
                TuiAction::StopJob => match store.get_job(job_id) {
                    Ok(Some(job)) => match super::workflow::ensure_transition(
                        job_id,
                        &job.job_status(),
                        super::workflow::JobAction::ControlSignal,
                    ) {
                        Ok(_) => {
                            match crate::control::request_job_control(job_id, ControlCommand::Stop)
                            {
                                Ok(_) => app.set_status("stop requested".to_string()),
                                Err(err) => app.set_status(format!("stop failed: {err}")),
                            }
                        }
                        Err(err) => app.set_status(format!("stop failed: {err}")),
                    },
                    Ok(None) => {
                        app.set_status(format!("stop failed: job '{job_id}' was not found"))
                    }
                    Err(err) => app.set_status(format!("stop failed: {err}")),
                },
            }
        }
        app.draw()?;
    }
    Ok(())
}

/// Surface corrupt event-log lines in the footer instead of swallowing them
/// (UI-28/30). Fires only when the cumulative count grows.
fn report_invalid_lines(tailer: &EventLogTailer, reported: &mut usize, app: &mut TuiApp) {
    let skipped = tailer.invalid_lines_skipped();
    if skipped > *reported {
        *reported = skipped;
        app.set_status(format!(
            "warning: {skipped} unparseable event log line(s) skipped"
        ));
    }
}
