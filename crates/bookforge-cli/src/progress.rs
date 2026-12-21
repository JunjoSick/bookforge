use std::{
    io::{BufWriter, IsTerminal, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use bookforge_core::{ProgressEvent, ProgressSink};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::envelope;
use crate::presentation::RunView;
use crate::sanitize::sanitize_terminal;

pub const PROGRESS_EVENT_QUEUE_CAPACITY: usize = 2048;

/// How often live renderers surface newly dropped events as durable
/// `DroppedEvents` records (UI-10). A burst of drops becomes a log line within
/// this interval instead of vanishing until shutdown.
const DROPPED_EVENTS_FLUSH_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum UiMode {
    Auto,
    Progress,
    /// Machine-readable stdout: every progress line is wrapped in the
    /// versioned JSON envelope (v2; see `crate::envelope`).
    Json,
    /// Deprecated alias reproducing the legacy pre-envelope stdout dialects
    /// byte-for-byte (`translate`/`resume`: raw `ProgressEvent` objects;
    /// `audiobook`: raw `{"event":…}` objects). For consumers pinned to v1.
    JsonV1,
    Quiet,
    /// Full-screen terminal dashboard (requires the `tui` build feature and a TTY).
    Tui,
}

impl UiMode {
    /// True when the mode suppresses all human-facing stdout chatter so a
    /// machine can own the stream (UI-22). `--ui json` and its legacy alias
    /// behave identically here.
    pub fn machine_stdout(self) -> bool {
        matches!(
            self,
            UiMode::Json | UiMode::JsonV1 | UiMode::Quiet | UiMode::Tui
        )
    }

    /// Inverse of [`UiMode::machine_stdout`].
    pub fn human_stdout(self) -> bool {
        !self.machine_stdout()
    }
}

// Keep the event inline as in the original bounded queue. Boxing every
// progress event for the occasional flush would add a hot-path allocation.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
enum ProgressMessage {
    Event(ProgressEvent),
    Flush(tokio::sync::oneshot::Sender<()>),
}

impl ProgressMessage {
    fn persist(self, writer: &mut JsonlFileWriter) -> Result<Option<ProgressEvent>> {
        match self {
            Self::Event(event) => {
                writer.write_event(&event)?;
                Ok(Some(event))
            }
            Self::Flush(ack) => {
                writer.flush()?;
                let _ = ack.send(());
                Ok(None)
            }
        }
    }
}

/// A progress sink that sends events over a bounded mpsc channel using
/// try_send. If the channel is full, events are dropped and counted.
struct ChannelProgressSink {
    tx: mpsc::Sender<ProgressMessage>,
    dropped: Arc<AtomicUsize>,
}

impl ChannelProgressSink {
    fn new(tx: mpsc::Sender<ProgressMessage>, dropped: Arc<AtomicUsize>) -> Self {
        Self { tx, dropped }
    }
}

impl ProgressSink for ChannelProgressSink {
    fn emit(&self, event: ProgressEvent) {
        match self.tx.try_send(ProgressMessage::Event(event)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) | Err(mpsc::error::TrySendError::Closed(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn flush(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + '_>> {
        Box::pin(async {
            let (ack, done) = tokio::sync::oneshot::channel();
            // The barrier must wait for capacity and stay ordered with events.
            self.tx
                .send(ProgressMessage::Flush(ack))
                .await
                .map_err(|_| std::io::Error::other("progress reporter closed before flush"))?;
            done.await
                .map_err(|_| std::io::Error::other("progress reporter failed to flush"))
        })
    }
}

/// ProgressReporter spawns a background task that consumes ProgressEvents
/// and renders a terminal dashboard (progress mode) or writes JSONL lines.
pub struct ProgressReporter {
    tx: mpsc::Sender<ProgressMessage>,
    join: JoinHandle<Result<()>>,
    dropped: Arc<AtomicUsize>,
}

impl ProgressReporter {
    pub fn spawn_with_options(
        ui_mode: UiMode,
        jsonl_path: Option<PathBuf>,
        append: bool,
        cancel: Option<CancellationToken>,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<ProgressMessage>(PROGRESS_EVENT_QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicUsize::new(0));
        let dropped_clone = dropped.clone();

        let join = tokio::spawn(render_loop(
            rx,
            ui_mode,
            jsonl_path,
            append,
            dropped_clone,
            cancel,
        ));

        Self { tx, join, dropped }
    }

    pub fn sink(&self) -> Arc<dyn ProgressSink> {
        Arc::new(ChannelProgressSink::new(
            self.tx.clone(),
            self.dropped.clone(),
        ))
    }

    pub async fn shutdown(self) -> Result<()> {
        drop(self.tx);
        self.join
            .await
            .map_err(|e| anyhow::anyhow!("progress reporter join error: {e}"))??;
        Ok(())
    }
}

/// Return the number of events dropped since the previous call, so a burst of
/// queue-overflow losses becomes a durable `DroppedEvents` record with honest
/// accounting instead of being silently absorbed (UI-10).
fn take_newly_dropped(dropped: &AtomicUsize, reported: &mut usize) -> Option<usize> {
    let total = dropped.load(Ordering::Relaxed);
    if total > *reported {
        let fresh = total - *reported;
        *reported = total;
        Some(fresh)
    } else {
        None
    }
}

async fn render_loop(
    mut rx: mpsc::Receiver<ProgressMessage>,
    ui_mode: UiMode,
    jsonl_path: Option<PathBuf>,
    append: bool,
    dropped: Arc<AtomicUsize>,
    cancel: Option<CancellationToken>,
) -> Result<()> {
    let render_mode = resolve_render_mode(ui_mode, std::io::stderr().is_terminal());
    let mut file_writer = JsonlFileWriter::new(jsonl_path, append);

    #[cfg(feature = "tui")]
    if render_mode == RenderMode::Tui {
        // The TUI takes over stdout, so it needs a real terminal there. When
        // stdout is redirected (pipes, CI), fall back to a static renderer
        // while still persisting the JSONL log.
        if std::io::stdout().is_terminal() {
            return run_tui_attached(rx, file_writer, dropped, cancel).await;
        }
        let fallback = if std::io::stderr().is_terminal() {
            RenderMode::Progress
        } else {
            RenderMode::Quiet
        };
        let mut renderer = Renderer::new(fallback)?;
        let mut reported_drops = 0usize;
        while let Some(message) = rx.recv().await {
            let Some(event) = message.persist(&mut file_writer)? else {
                continue;
            };
            renderer.handle_event(&event)?;
        }
        flush_final_dropped_events(
            &dropped,
            &mut reported_drops,
            &mut file_writer,
            &mut renderer,
        )?;
        file_writer.flush()?;
        renderer.finish()?;
        return Ok(());
    }
    // `cancel` is only meaningful for the attached TUI path above.
    let _ = &cancel;

    let mut renderer = Renderer::new(render_mode)?;
    let mut reported_drops = 0usize;
    let mut drop_tick = tokio::time::interval(DROPPED_EVENTS_FLUSH_INTERVAL);
    drop_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Consume the immediate first tick so a clean start does not record drops.
    drop_tick.tick().await;

    loop {
        tokio::select! {
            maybe_event = rx.recv() => {
                let Some(message) = maybe_event else { break };
                let Some(event) = message.persist(&mut file_writer)? else { continue };
                renderer.handle_event(&event)?;
            }
            _ = drop_tick.tick() => {
                flush_final_dropped_events(
                    &dropped,
                    &mut reported_drops,
                    &mut file_writer,
                    &mut renderer,
                )?;
            }
        }
    }

    flush_final_dropped_events(
        &dropped,
        &mut reported_drops,
        &mut file_writer,
        &mut renderer,
    )?;
    file_writer.flush()?;
    renderer.finish()?;

    let d = dropped.load(Ordering::Relaxed);
    if d > 0 {
        eprintln!("({d} progress events dropped)");
    }

    Ok(())
}

/// Persist and render any event-bucket overflow that happened since the last
/// call. Writers append the `DroppedEvents` marker into the replay log so the
/// gap stays visible in `tail`/`watch`/serve replays forever.
fn flush_final_dropped_events(
    dropped: &AtomicUsize,
    reported: &mut usize,
    file_writer: &mut JsonlFileWriter,
    renderer: &mut Renderer,
) -> Result<()> {
    if let Some(count) = take_newly_dropped(dropped, reported) {
        let event = ProgressEvent::DroppedEvents {
            count,
            timestamp_ms: bookforge_core::progress::now_ms(),
        };
        file_writer.write_event(&event)?;
        renderer.handle_event(&event)?;
    }
    Ok(())
}

/// Run the attached full-screen dashboard, persisting events to the JSONL log
/// as they arrive. Restores the terminal on every exit path.
#[cfg(feature = "tui")]
async fn run_tui_attached(
    mut rx: mpsc::Receiver<ProgressMessage>,
    mut file_writer: JsonlFileWriter,
    dropped: Arc<AtomicUsize>,
    cancel: Option<CancellationToken>,
) -> Result<()> {
    use crate::tui::{TuiApp, TuiMode};

    let mut app = TuiApp::new(TuiMode::Attached)?;
    let loop_result = drive_attached_tui(
        &mut app,
        &mut rx,
        &mut file_writer,
        &dropped,
        cancel.as_ref(),
    )
    .await;
    let restore_result = app.restore();
    file_writer.flush().ok();
    loop_result.and(restore_result)?;

    let d = dropped.load(Ordering::Relaxed);
    if d > 0 {
        eprintln!("({d} progress events dropped)");
    }
    Ok(())
}

#[cfg(feature = "tui")]
async fn drive_attached_tui(
    app: &mut crate::tui::TuiApp,
    rx: &mut mpsc::Receiver<ProgressMessage>,
    file_writer: &mut JsonlFileWriter,
    dropped: &AtomicUsize,
    cancel: Option<&CancellationToken>,
) -> Result<()> {
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(120));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Consume the immediate first tick so a clean start does not record drops.
    tick.tick().await;
    let mut reported_drops = 0usize;
    app.draw()?;

    loop {
        tokio::select! {
            maybe_event = rx.recv() => {
                match maybe_event {
                    Some(message) => {
                        let Some(event) = message.persist(file_writer)? else { continue };
                        app.fold(&event);
                    }
                    None => {
                        app.draw()?;
                        break;
                    }
                }
            }
            _ = tick.tick() => {
                if let Some(count) =
                    take_newly_dropped(dropped, &mut reported_drops)
                {
                    let event = ProgressEvent::DroppedEvents {
                        count,
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    };
                    file_writer.write_event(&event)?;
                    app.fold(&event);
                }
                if app.pump_input()? {
                    // Quitting before the run finishes cancels it at the next
                    // safe boundary (Ctrl-C cannot reach the SIGINT handler
                    // while the terminal is in raw mode). The token is shared
                    // with the worker, so attached TUIs quit truthfully for
                    // both `translate` and `resume` (UI-2): no orphaned
                    // headless worker keeps spending after the user leaves.
                    if !app.view.finished && let Some(token) = cancel {
                        token.cancel();
                    }
                    app.draw().ok();
                    break;
                }
                app.draw()?;
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RenderMode {
    Quiet,
    Progress,
    /// JSON lines on stdout. `legacy_v1` selects the historical raw-line
    /// dialect (`--ui json-v1`) instead of the versioned envelope.
    JsonStdout {
        legacy_v1: bool,
    },
    #[cfg(feature = "tui")]
    Tui,
}

fn resolve_render_mode(ui_mode: UiMode, stderr_is_tty: bool) -> RenderMode {
    match ui_mode {
        UiMode::Auto if stderr_is_tty => RenderMode::Progress,
        UiMode::Auto => RenderMode::Quiet,
        UiMode::Progress => RenderMode::Progress,
        UiMode::Json => RenderMode::JsonStdout { legacy_v1: false },
        UiMode::JsonV1 => RenderMode::JsonStdout { legacy_v1: true },
        UiMode::Quiet => RenderMode::Quiet,
        UiMode::Tui => {
            #[cfg(feature = "tui")]
            {
                RenderMode::Tui
            }
            // Without the `tui` feature, behave like the closest static mode.
            #[cfg(not(feature = "tui"))]
            {
                if stderr_is_tty {
                    RenderMode::Progress
                } else {
                    RenderMode::Quiet
                }
            }
        }
    }
}

/// Upper bound on events buffered before the lazy log path is known. Real runs
/// emit only a handful of events before `JobCreated`; the cap just guards a
/// job-less stream from growing unbounded.
const PENDING_EVENTS_CAP: usize = 1024;

struct JsonlFileWriter {
    path: Option<PathBuf>,
    writer: Option<BufWriter<std::fs::File>>,
    failed: bool,
    last_flush: Instant,
    append: bool,
    /// Events emitted before the lazy log path opens (i.e. before `JobCreated`),
    /// held so they still land in the persisted log once it is created.
    pending: Vec<ProgressEvent>,
}

impl JsonlFileWriter {
    fn new(path: Option<PathBuf>, append: bool) -> Self {
        Self {
            path,
            writer: None,
            failed: false,
            last_flush: Instant::now(),
            append,
            pending: Vec::new(),
        }
    }

    fn ensure_open(&mut self) -> Result<()> {
        if self.writer.is_some() || self.failed {
            return Ok(());
        }
        let Some(path) = self.path.as_ref() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                anyhow::anyhow!("cannot create JSONL progress log {}: {err}", path.display())
            })?;
        }
        let file_result = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(self.append)
            .truncate(!self.append)
            .open(path);
        match file_result {
            Ok(file) => {
                self.writer = Some(BufWriter::new(file));
                self.last_flush = Instant::now();
                Ok(())
            }
            Err(err) => {
                // A failed log open must FAIL the run, not degrade into a
                // silent warn-and-continue that drops every subsequent event.
                // The reporter surfaces the original error and stops; replay
                // consumers then see an honest failure instead of a gap.
                self.failed = true;
                Err(anyhow::anyhow!(
                    "cannot create JSONL progress log {}: {err}",
                    path.display()
                ))
            }
        }
    }

    fn write_event(&mut self, event: &ProgressEvent) -> Result<()> {
        // Lazy open: if no path was explicitly provided, derive the default
        // job-based path when JobCreated arrives. Events emitted *before*
        // JobCreated (early stages, segmentation) are buffered so the persisted
        // log is complete for replay-based consumers (`watch`, `serve`, `tail`).
        if self.path.is_none() && self.writer.is_none() && !self.failed {
            if let ProgressEvent::JobCreated { job_id, .. } = event {
                let run_dir = PathBuf::from(".bookforge/runs").join(job_id);
                std::fs::create_dir_all(&run_dir)?;
                self.path = Some(run_dir.join("events.jsonl"));
            } else {
                if self.pending.len() < PENDING_EVENTS_CAP {
                    self.pending.push(event.clone());
                }
                return Ok(());
            }
        }

        self.ensure_open()?;
        let Some(writer) = self.writer.as_mut() else {
            return Ok(());
        };

        // Flush any events buffered before the log path was known, in order.
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            for buffered in &pending {
                writeln!(writer, "{}", serde_json::to_string(buffered)?)?;
            }
        }

        writeln!(writer, "{}", serde_json::to_string(event)?)?;
        if is_important_event(event)
            || self.last_flush.elapsed() >= std::time::Duration::from_secs(2)
        {
            writer.flush()?;
            self.last_flush = Instant::now();
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(writer) = self.writer.as_mut() {
            writer.flush()?;
        }
        Ok(())
    }
}

enum Renderer {
    Quiet,
    JsonStdout { legacy_v1: bool },
    // Boxed: `ProgressBars` is far larger than the other variants.
    Progress(Box<ProgressBars>),
}

impl Renderer {
    fn new(mode: RenderMode) -> Result<Self> {
        match mode {
            RenderMode::Quiet => Ok(Renderer::Quiet),
            RenderMode::JsonStdout { legacy_v1 } => Ok(Renderer::JsonStdout { legacy_v1 }),
            RenderMode::Progress => Ok(Renderer::Progress(Box::new(ProgressBars::new()?))),
            #[cfg(feature = "tui")]
            RenderMode::Tui => {
                unreachable!("tui render mode is handled before constructing a Renderer")
            }
        }
    }

    fn handle_event(&mut self, event: &ProgressEvent) -> Result<()> {
        match self {
            Renderer::Quiet => Ok(()),
            Renderer::JsonStdout { legacy_v1 } => {
                if *legacy_v1 {
                    // v1 contract: raw `ProgressEvent` objects, byte-identical
                    // to the file log.
                    println!("{}", serde_json::to_string(event)?);
                } else {
                    println!("{}", envelope::stdout_line(envelope::KIND_EVENT, event));
                }
                Ok(())
            }
            Renderer::Progress(bars) => bars.handle_event(event),
        }
    }

    fn finish(&mut self) -> Result<()> {
        match self {
            Renderer::Progress(bars) => bars.finish(),
            _ => Ok(()),
        }
    }
}

struct ProgressBars {
    multi: indicatif::MultiProgress,
    stage_bar: indicatif::ProgressBar,
    seg_bar: indicatif::ProgressBar,
    batch_bar: indicatif::ProgressBar,
    rate_bar: indicatif::ProgressBar,
    checkpoint_bar: indicatif::ProgressBar,
    /// Canonical presentation view (UI-31): the shared RunState+EpochTracker
    /// fold, so the bars below only render numbers sourced from here.
    view: RunView,
}

impl ProgressBars {
    fn new() -> Result<Self> {
        use indicatif::{MultiProgress, ProgressBar, ProgressStyle};

        let multi = MultiProgress::new();
        let stage_bar = multi.add(
            ProgressBar::new_spinner()
                .with_style(
                    ProgressStyle::with_template("{spinner:.green} {msg}")
                        .context("invalid stage progress template")?
                        .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]),
                )
                .with_message("Starting..."),
        );
        let seg_bar = multi.add(
            ProgressBar::new(0)
                .with_style(
                    ProgressStyle::with_template(
                        "  Segments: [{bar:20.cyan/blue}] {pos}/{len} ({msg})",
                    )
                    .context("invalid segment progress template")?,
                )
                .with_message("0 cached"),
        );
        let batch_bar = multi.add(
            ProgressBar::new_spinner()
                .with_style(
                    ProgressStyle::with_template("{spinner:.yellow} Batches: {msg}")
                        .context("invalid batch progress template")?
                        .tick_strings(&["-", "\\", "|", "/"]),
                )
                .with_message("queuing..."),
        );
        let rate_bar = multi.add(
            ProgressBar::new_spinner()
                .with_style(
                    ProgressStyle::with_template("  {msg}")
                        .context("invalid rate progress template")?,
                )
                .with_message(""),
        );
        let checkpoint_bar = multi.add(
            ProgressBar::new_spinner()
                .with_style(
                    ProgressStyle::with_template("  Checkpoint: {msg}")
                        .context("invalid checkpoint progress template")?,
                )
                .with_message("flushed 0"),
        );

        Ok(Self {
            multi,
            stage_bar,
            seg_bar,
            batch_bar,
            rate_bar,
            checkpoint_bar,
            view: RunView::new(),
        })
    }

    fn handle_event(&mut self, event: &ProgressEvent) -> Result<()> {
        // Fold first so the bars below render numbers from a single source of
        // truth; the match only handles indicatif-specific presentation.
        self.view.fold(event);
        match event {
            ProgressEvent::StageStarted { stage, .. } => {
                self.stage_bar.set_message(format!("{stage}..."));
            }
            ProgressEvent::StageFinished { .. } => {
                self.stage_bar.set_message("translating...");
                self.stage_bar
                    .enable_steady_tick(std::time::Duration::from_millis(80));
            }
            ProgressEvent::SegmentationFinished { .. } => {
                self.seg_bar.set_length(self.view.total_segments as u64);
                self.seg_bar
                    .set_message(format!("{} cached", self.view.cached));
            }
            ProgressEvent::CacheScanFinished { .. } | ProgressEvent::ProgressRestored { .. } => {
                self.seg_bar.set_length(self.view.total_segments as u64);
                self.seg_bar.set_position(self.view.done_segments as u64);
                self.seg_bar
                    .set_message(format!("{} cached", self.view.cached));
            }
            ProgressEvent::SegmentFinished { status, .. } => match status.as_str() {
                "succeeded" | "skipped_cached" | "needs_review" | "failed" => {
                    self.seg_bar.set_position(self.view.done_segments as u64);
                    self.rate_bar.set_message(format!(
                        "{}/{} done, {}, ETA {}",
                        self.view.done_segments,
                        self.view.total_segments,
                        crate::presentation::format_rate(self.view.segments_per_minute()),
                        crate::presentation::format_eta(self.view.eta_secs()),
                    ));
                }
                _ => {}
            },
            ProgressEvent::RequestStarted { .. } | ProgressEvent::RequestFinished { .. } => {
                self.batch_bar
                    .set_message(format!("{} active", self.view.active_requests));
            }
            ProgressEvent::CheckpointFlushed { .. } => {
                self.checkpoint_bar
                    .set_message(format!("flushed {}", self.view.checkpoint_flushed));
            }
            ProgressEvent::JobPaused { .. } => {
                self.stage_bar.set_message("paused");
                self.batch_bar.set_message("paused");
                self.rate_bar.set_message("paused");
            }
            ProgressEvent::JobResumed { .. } => {
                self.stage_bar.set_message("translating...");
                self.batch_bar
                    .set_message(format!("{} active", self.view.active_requests));
            }
            ProgressEvent::BatchQueued { batch_id, .. } => {
                self.batch_bar
                    .set_message(format!("batch {batch_id} queued"));
            }
            ProgressEvent::BatchSplit { batch_id, .. } => {
                self.batch_bar
                    .set_message(format!("batch {batch_id} split"));
            }
            ProgressEvent::RuntimeConfigChanged {
                revision,
                changed_fields,
                application,
                ..
            } => {
                self.multi
                    .println(format!(
                        "  [runtime r{revision}] {} -> {}",
                        changed_fields.join(", "),
                        application.join(", ")
                    ))
                    .ok();
            }
            // `changed_fields`/`application` above are crate-generated
            // identifiers, but rejection reasons and warning/error messages
            // carry provider- or book-controlled text; sanitize anything
            // external before the terminal sees it (UI-5).
            ProgressEvent::RuntimeConfigRejected {
                revision, message, ..
            } => {
                let revision = revision.map_or_else(String::new, |value| format!(" r{value}"));
                self.multi
                    .println(format!(
                        "  [runtime{revision} rejected] {}",
                        sanitize_terminal(message)
                    ))
                    .ok();
            }
            ProgressEvent::Warning { message, .. } => {
                self.multi
                    .println(format!("  [warn] {}", sanitize_terminal(message)))
                    .ok();
            }
            ProgressEvent::Error { message, .. } => {
                self.multi
                    .println(format!("  [error] {}", sanitize_terminal(message)))
                    .ok();
            }
            ProgressEvent::DroppedEvents { count, .. } => {
                self.multi
                    .println(format!(
                        "  [dropped] {count} progress event(s) lost to queue overflow"
                    ))
                    .ok();
            }
            ProgressEvent::TranslationFinished {
                needs_review,
                failed,
                ..
            } => {
                self.seg_bar.set_position(self.view.done_segments as u64);
                self.seg_bar.finish_with_message(format!(
                    "{} done, {} needs review, {} failed",
                    self.view.done_segments, *needs_review, *failed
                ));
                self.stage_bar.finish_and_clear();
                self.batch_bar.finish_and_clear();
                self.rate_bar.finish_and_clear();
                self.checkpoint_bar.finish_and_clear();
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        self.multi.clear().ok();
        Ok(())
    }
}

fn is_important_event(event: &ProgressEvent) -> bool {
    match event {
        ProgressEvent::Error { .. }
        | ProgressEvent::JobPaused { .. }
        | ProgressEvent::JobResumed { .. }
        | ProgressEvent::RuntimeConfigChanged { .. }
        | ProgressEvent::RuntimeConfigRejected { .. }
        | ProgressEvent::ProgressRestored { .. }
        | ProgressEvent::RequestStarted { .. }
        | ProgressEvent::Warning { .. }
        | ProgressEvent::BatchRepairFinished { .. }
        | ProgressEvent::CheckpointFlushed { .. }
        | ProgressEvent::TranslationFinished { .. }
        | ProgressEvent::DroppedEvents { .. } => true,
        ProgressEvent::RequestFinished { status, .. } => status != "ok",
        _ => false,
    }
}

pub(crate) async fn finalize_reporter<T>(
    result: Result<T, anyhow::Error>,
    reporter: crate::progress::ProgressReporter,
) -> Result<T> {
    let reporter_result = reporter.shutdown().await;
    match (result, reporter_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(e)) => Err(e),
        (Err(e), Ok(())) => Err(e),
        (Err(main_err), Err(progress_err)) => Err(anyhow::anyhow!(
            "{main_err}; additionally progress reporter failed: {progress_err}"
        )),
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn finalization_preserves_values_and_both_errors() {
        for main_fails in [false, true] {
            for reporter_fails in [false, true] {
                let (tx, _rx) = tokio::sync::mpsc::channel(1);
                let reporter = super::ProgressReporter {
                    tx,
                    join: tokio::spawn(async move {
                        if reporter_fails {
                            anyhow::bail!("report failure");
                        }
                        Ok(())
                    }),
                    dropped: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                };
                let result = if main_fails {
                    Err(anyhow::anyhow!("main failure"))
                } else {
                    Ok(42)
                };
                let result = super::finalize_reporter(result, reporter).await;
                if !main_fails && !reporter_fails {
                    assert_eq!(result.unwrap(), 42);
                } else {
                    let error = result.unwrap_err().to_string();
                    assert_eq!(error.contains("main failure"), main_fails);
                    assert_eq!(error.contains("report failure"), reporter_fails);
                }
            }
        }
    }

    use super::*;

    #[test]
    fn ui_auto_uses_progress_when_tty() {
        assert_eq!(
            resolve_render_mode(UiMode::Auto, true),
            RenderMode::Progress
        );
    }

    #[test]
    fn ui_auto_uses_quiet_when_not_tty() {
        assert_eq!(resolve_render_mode(UiMode::Auto, false), RenderMode::Quiet);
    }

    #[test]
    fn ui_progress_always_uses_progress() {
        assert_eq!(
            resolve_render_mode(UiMode::Progress, false),
            RenderMode::Progress
        );
        assert_eq!(
            resolve_render_mode(UiMode::Progress, true),
            RenderMode::Progress
        );
    }

    #[test]
    fn ui_json_always_uses_json_stdout() {
        assert_eq!(
            resolve_render_mode(UiMode::Json, false),
            RenderMode::JsonStdout { legacy_v1: false }
        );
        assert_eq!(
            resolve_render_mode(UiMode::Json, true),
            RenderMode::JsonStdout { legacy_v1: false }
        );
    }

    #[test]
    fn ui_json_v1_selects_the_legacy_raw_stdout_dialect() {
        assert_eq!(
            resolve_render_mode(UiMode::JsonV1, false),
            RenderMode::JsonStdout { legacy_v1: true }
        );
        assert_eq!(
            resolve_render_mode(UiMode::JsonV1, true),
            RenderMode::JsonStdout { legacy_v1: true }
        );
    }

    /// The human-stdout gate treats `json` and its deprecated `json-v1`
    /// alias identically (UI-22 contract extended to the new mode).
    #[test]
    fn json_modes_suppress_human_stdout() {
        for mode in [UiMode::Json, UiMode::JsonV1, UiMode::Quiet, UiMode::Tui] {
            assert!(mode.machine_stdout(), "{mode:?} must suppress human stdout");
            assert!(!mode.human_stdout());
        }
        for mode in [UiMode::Auto, UiMode::Progress] {
            assert!(mode.human_stdout(), "{mode:?} is human-facing");
        }
    }

    #[test]
    fn ui_quiet_always_uses_quiet() {
        assert_eq!(resolve_render_mode(UiMode::Quiet, false), RenderMode::Quiet);
        assert_eq!(resolve_render_mode(UiMode::Quiet, true), RenderMode::Quiet);
    }

    #[test]
    fn translation_finished_counts_all_terminal_segments() {
        let mut bars = ProgressBars::new().expect("progress bars should initialize");
        bars.handle_event(&ProgressEvent::SegmentationFinished {
            segment_count: 4,
            timestamp_ms: 0,
        })
        .expect("segmentation event should render");

        bars.handle_event(&ProgressEvent::TranslationFinished {
            succeeded: 1,
            cached: 1,
            needs_review: 1,
            failed: 1,
            input_tokens: 0,
            output_tokens: 0,
            elapsed_ms: 0,
            timestamp_ms: 0,
        })
        .expect("translation finished event should render");

        assert_eq!(bars.view.done_segments, 4);
        assert_eq!(bars.seg_bar.position(), 4);
    }

    /// With --progress-jsonl set, events are written to file regardless of
    /// quiet mode (no progress bars, no stdout).
    #[tokio::test]
    async fn flush_makes_queued_events_readable_before_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("progress.jsonl");
        let reporter =
            ProgressReporter::spawn_with_options(UiMode::Quiet, Some(path.clone()), false, None);
        let sink = reporter.sink();
        for index in 1..=2 {
            sink.emit(ProgressEvent::StageStarted {
                stage: format!("batch-{index}"),
                timestamp_ms: index,
            });
            sink.flush().await.unwrap();
            let log = std::fs::read_to_string(&path).unwrap();
            assert_eq!(log.lines().count(), index as usize);
            assert!(log.contains(&format!("batch-{index}")));
        }
        drop(sink);
        reporter.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn progress_jsonl_writes_file_in_quiet_mode() {
        let path =
            std::env::temp_dir().join(format!("bookforge-test-quiet-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (tx, rx) = mpsc::channel::<ProgressMessage>(16);

        // Spawn reporter in quiet mode with JSONL file
        let reporter_task = render_loop(
            rx,
            UiMode::Quiet,
            Some(path.clone()),
            false,
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let handle = tokio::spawn(reporter_task);

        tx.send(ProgressMessage::Event(ProgressEvent::StageStarted {
            stage: "test".to_string(),
            timestamp_ms: 0,
        }))
        .await
        .unwrap();
        tx.send(ProgressMessage::Event(ProgressEvent::StageFinished {
            stage: "test".to_string(),
            timestamp_ms: 0,
        }))
        .await
        .unwrap();
        drop(tx);

        handle.await.unwrap().unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("StageStarted"));
        assert!(content.contains("StageFinished"));
    }

    /// Events emitted before the log path opens (e.g. `SegmentationFinished`,
    /// which the translate flow emits before `JobCreated`) must still land in
    /// the persisted log, in order, so replay consumers see the segment total.
    #[test]
    fn jsonl_writer_flushes_events_buffered_before_open() {
        let path = std::env::temp_dir().join(format!(
            "bookforge-test-pending-{}.jsonl",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        let mut writer = JsonlFileWriter::new(Some(path.clone()), false);
        // Simulate an event emitted before the log destination was known.
        writer.pending.push(ProgressEvent::SegmentationFinished {
            segment_count: 7,
            timestamp_ms: 1,
        });
        writer
            .write_event(&ProgressEvent::JobCreated {
                job_id: "pending-test".to_string(),
                input_path: "in.epub".to_string(),
                output_path: "out.epub".to_string(),
                timestamp_ms: 2,
            })
            .unwrap();
        writer.flush().unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        let first_line = content.lines().next().unwrap_or_default();
        assert!(
            first_line.contains("SegmentationFinished"),
            "buffered pre-open event must be written first, got: {first_line}"
        );
        assert!(content.contains("JobCreated"));
        assert!(writer.pending.is_empty());
    }

    /// With --progress-jsonl and --ui json, both stdout JSON and file are emitted.
    #[tokio::test]
    async fn progress_jsonl_writes_file_in_json_stdout_mode() {
        let path =
            std::env::temp_dir().join(format!("bookforge-test-json-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (tx, rx) = mpsc::channel::<ProgressMessage>(16);

        let reporter_task = render_loop(
            rx,
            UiMode::Json,
            Some(path.clone()),
            false,
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let handle = tokio::spawn(reporter_task);

        tx.send(ProgressMessage::Event(ProgressEvent::StageStarted {
            stage: "json_test".to_string(),
            timestamp_ms: 0,
        }))
        .await
        .unwrap();
        drop(tx);

        handle.await.unwrap().unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("StageStarted"));
    }

    /// With --progress-jsonl and --ui progress, both bars and file are emitted.
    #[tokio::test]
    async fn progress_jsonl_writes_file_in_progress_mode() {
        let path = std::env::temp_dir().join(format!(
            "bookforge-test-progress-{}.jsonl",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let (tx, rx) = mpsc::channel::<ProgressMessage>(16);

        let reporter_task = render_loop(
            rx,
            UiMode::Progress,
            Some(path.clone()),
            false,
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let handle = tokio::spawn(reporter_task);

        tx.send(ProgressMessage::Event(ProgressEvent::Warning {
            kind: "test".to_string(),
            message: "testing".to_string(),
            timestamp_ms: 0,
        }))
        .await
        .unwrap();
        drop(tx);

        handle.await.unwrap().unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("Warning"));
    }

    /// A JSONL open failure (unwritable location) must surface as an error
    /// from the reporter, not be silently absorbed into a warn-and-continue
    /// that drops every event from the durable log.
    #[tokio::test]
    async fn jsonl_open_failure_surfaces_as_an_error() {
        let blocker = std::env::temp_dir().join(format!(
            "bookforge-test-blocker-{}.jsonl",
            std::process::id()
        ));
        std::fs::write(&blocker, b"a plain file").expect("blocker writes");
        let bad_path = blocker.join("events.jsonl");

        let (tx, rx) = mpsc::channel::<ProgressMessage>(16);
        let handle = tokio::spawn(render_loop(
            rx,
            UiMode::Quiet,
            Some(bad_path),
            false,
            Arc::new(AtomicUsize::new(0)),
            None,
        ));

        tx.send(ProgressMessage::Event(ProgressEvent::StageStarted {
            stage: "boom".to_string(),
            timestamp_ms: 0,
        }))
        .await
        .unwrap();
        drop(tx);

        let result = handle.await.expect("render loop should not panic");
        let error = result.expect_err("JSONL open failure must surface");
        assert!(
            error.to_string().contains("JSONL progress log"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_file(&blocker);
    }

    /// UI-10: queue overflow must be reported with honest accounting. The
    /// delta helper only surfaces fresh drops once each.
    #[test]
    fn newly_dropped_events_are_reported_exactly_once_per_batch() {
        let dropped = Arc::new(AtomicUsize::new(0));
        let mut reported = 0usize;

        assert!(take_newly_dropped(&dropped, &mut reported).is_none());

        dropped.fetch_add(7, Ordering::Relaxed);
        assert_eq!(take_newly_dropped(&dropped, &mut reported), Some(7));
        assert!(take_newly_dropped(&dropped, &mut reported).is_none());

        dropped.fetch_add(2, Ordering::Relaxed);
        assert_eq!(take_newly_dropped(&dropped, &mut reported), Some(2));
        assert_eq!(reported, 9);
    }

    /// UI-10: a `DroppedEvents` marker written through the JSONL writer lands
    /// in the durable replay log so burst losses stay visible to tail/watch.
    #[test]
    fn dropped_events_marker_is_persisted_to_the_replay_log() {
        let path = std::env::temp_dir().join(format!(
            "bookforge-test-dropped-{}.jsonl",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        let mut writer = JsonlFileWriter::new(Some(path.clone()), false);
        writer
            .write_event(&ProgressEvent::DroppedEvents {
                count: 12,
                timestamp_ms: 42,
            })
            .unwrap();
        writer.flush().unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        let parsed: serde_json::Value = serde_json::from_str(content.trim())
            .expect("dropped-events marker should be valid JSONL");
        assert_eq!(parsed["DroppedEvents"]["count"], 12);
    }

    #[test]
    fn critical_events_are_correctly_identified() {
        // Error is critical
        assert!(is_important_event(&ProgressEvent::Error {
            kind: "test".into(),
            message: "test".into(),
            timestamp_ms: 0,
        }));
        // Warning is critical
        assert!(is_important_event(&ProgressEvent::Warning {
            kind: "test".into(),
            message: "test".into(),
            timestamp_ms: 0,
        }));
        assert!(is_important_event(&ProgressEvent::RuntimeConfigChanged {
            revision: 1,
            changed_fields: vec!["concurrency".to_string()],
            application: vec!["next_request".to_string()],
            timestamp_ms: 0,
        }));
        assert!(is_important_event(&ProgressEvent::RuntimeConfigRejected {
            revision: Some(2),
            message: "invalid".to_string(),
            timestamp_ms: 0,
        }));
        // BatchRepairFinished is critical
        assert!(is_important_event(&ProgressEvent::BatchRepairFinished {
            repaired_items: 0,
            still_failed_items: 1,
            timestamp_ms: 0,
        }));
        // CheckpointFlushed is critical
        assert!(is_important_event(&ProgressEvent::CheckpointFlushed {
            segment_id: None,
            flushed_count: 1,
            latency_ms: None,
            timestamp_ms: 0,
        }));
        // TranslationFinished is critical
        assert!(is_important_event(&ProgressEvent::TranslationFinished {
            succeeded: 0,
            cached: 0,
            needs_review: 0,
            failed: 0,
            input_tokens: 0,
            output_tokens: 0,
            elapsed_ms: 0,
            timestamp_ms: 0,
        }));
        // RequestFinished with non-ok status is critical
        assert!(is_important_event(&ProgressEvent::RequestFinished {
            request_id: "x".into(),
            batch_id: None,
            segment_id: None,
            status: "rate_limited".into(),
            latency_ms: 0,
            status_code: None,
            finish_reason: None,
            retry_count: 0,
            input_tokens: None,
            output_tokens: None,
            error_kind: None,
            timestamp_ms: 0,
        }));
        // RequestFinished with ok status is NOT critical
        assert!(!is_important_event(&ProgressEvent::RequestFinished {
            request_id: "x".into(),
            batch_id: None,
            segment_id: None,
            status: "ok".into(),
            latency_ms: 0,
            status_code: None,
            finish_reason: None,
            retry_count: 0,
            input_tokens: None,
            output_tokens: None,
            error_kind: None,
            timestamp_ms: 0,
        }));
        // StageStarted is NOT critical
        assert!(!is_important_event(&ProgressEvent::StageStarted {
            stage: "test".into(),
            timestamp_ms: 0,
        }));
    }
}
