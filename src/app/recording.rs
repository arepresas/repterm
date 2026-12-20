use super::App;
use crate::recording::{
    self, parse_extra_terms, AsciicastRecorder, Recording, RedactionOptions,
    DEFAULT_MAX_RECORDING_BYTES,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PREVIEW_MAX_CHARS: usize = 20_000;
const NOTICE_SECONDS: f64 = 4.0;

pub(super) struct ActiveRecording {
    started: Instant,
    recorder: AsciicastRecorder,
    output_rx: Receiver<(Instant, Vec<u8>)>,
    budget: Arc<OutputBudget>,
    last_size: (u16, u16),
}

struct OutputBudget {
    remaining: AtomicUsize,
    truncated: AtomicBool,
}

impl OutputBudget {
    fn new(max_bytes: usize) -> Self {
        Self {
            remaining: AtomicUsize::new(max_bytes),
            truncated: AtomicBool::new(false),
        }
    }

    fn is_truncated(&self) -> bool {
        self.truncated.load(Ordering::Acquire)
    }

    fn mark_truncated(&self) {
        self.truncated.store(true, Ordering::Release);
    }

    fn reserve(&self, requested: usize) -> usize {
        if self.is_truncated() {
            return 0;
        }
        let mut remaining = self.remaining.load(Ordering::Acquire);
        loop {
            if remaining == 0 {
                self.mark_truncated();
                return 0;
            }
            let accepted = requested.min(remaining);
            match self.remaining.compare_exchange_weak(
                remaining,
                remaining - accepted,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    if accepted < requested {
                        self.mark_truncated();
                    }
                    return accepted;
                }
                Err(updated) => remaining = updated,
            }
        }
    }
}

fn enqueue_output_chunk(
    tx: &Mutex<mpsc::Sender<(Instant, Vec<u8>)>>,
    budget: &OutputBudget,
    bytes: &[u8],
) {
    if bytes.is_empty() || budget.is_truncated() {
        return;
    }
    let accepted = budget.reserve(bytes.len());
    if accepted == 0 {
        budget.mark_truncated();
        return;
    }
    let chunk = bytes[..accepted].to_vec();
    if let Ok(tx) = tx.lock() {
        let _ = tx.send((Instant::now(), chunk));
    }
}

pub(super) struct RecordingReview {
    recording: Recording,
    pane_title: String,
    path: String,
    redact: bool,
    extra_terms: String,
    error: Option<String>,
    preview: String,
    preview_dirty: bool,
}

impl App {
    pub(super) fn active_pane_recording(&self) -> bool {
        self.tabs
            .active_pane_id()
            .is_some_and(|id| self.recordings.contains_key(&id))
    }

    pub(super) fn recording_indicator(&self) -> Option<String> {
        if let Some(active) = self
            .tabs
            .active_pane_id()
            .and_then(|id| self.recordings.get(&id))
        {
            return Some(format!("REC {}s", active.started.elapsed().as_secs()));
        }
        if self.recordings.is_empty() {
            None
        } else {
            Some(format!("REC {}", self.recordings.len()))
        }
    }

    pub(super) fn toggle_active_recording(&mut self, ctx: &egui::Context) {
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        if self.recordings.contains_key(&pane_id) {
            self.stop_recording(pane_id);
        } else {
            self.start_recording(pane_id);
        }
        ctx.request_repaint();
    }

    fn start_recording(&mut self, pane_id: u64) {
        if self.recordings.contains_key(&pane_id) {
            return;
        }
        let (tx, rx) = mpsc::channel::<(Instant, Vec<u8>)>();
        let budget = Arc::new(OutputBudget::new(DEFAULT_MAX_RECORDING_BYTES));
        // `Sender` is not Sync, so the output callback (which must be Send +
        // Sync) shares it behind a mutex. Reserving bytes from the 16 MiB
        // budget before queueing bounds queued memory while letting bursts
        // exceed any small slot limit; only budget exhaustion marks the
        // recording truncated.
        let tx = Arc::new(Mutex::new(tx));
        let sink_budget = budget.clone();
        let sink = Arc::new(move |bytes: &[u8]| {
            enqueue_output_chunk(&tx, &sink_budget, bytes);
        });
        let Some(pane) = self.tabs.pane_mut(pane_id) else {
            return;
        };
        let (cols, rows) = pane.backend.terminal_size();
        pane.backend.set_output_sink(Some(sink));
        let started = Instant::now();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|elapsed| elapsed.as_secs());
        let recorder = AsciicastRecorder::new(cols, rows, timestamp);
        self.recordings.insert(
            pane_id,
            ActiveRecording {
                started,
                recorder,
                output_rx: rx,
                budget,
                last_size: (cols, rows),
            },
        );
        log::info!("started asciicast recording for pane {pane_id}");
    }

    pub(super) fn stop_recording(&mut self, pane_id: u64) {
        let Some(mut active) = self.recordings.remove(&pane_id) else {
            return;
        };
        if let Some(pane) = self.tabs.pane_mut(pane_id) {
            pane.backend.set_output_sink(None);
        }
        // The output callback may still be finishing one last send on the PTY
        // reader thread. Drain until the channel closes (bounded wait) so the
        // final bytes before Stop are not lost.
        let deadline = Instant::now() + Duration::from_millis(25);
        loop {
            match active.output_rx.try_recv() {
                Ok((at, bytes)) => {
                    let elapsed = at.saturating_duration_since(active.started);
                    active.recorder.record_output(elapsed, &bytes);
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::yield_now();
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        if active.budget.is_truncated() {
            active.recorder.mark_truncated();
        }
        let finished = active.recorder.finish();
        let pane_title = self.tabs.pane_title(pane_id).unwrap_or("shell").to_owned();
        log::info!(
            "stopped asciicast recording for pane {pane_id}: {} events, truncated={}",
            finished.events().len(),
            finished.is_truncated()
        );
        let preview = finished.preview(&RedactionOptions::secrets(), PREVIEW_MAX_CHARS);
        self.recording_review = Some(RecordingReview {
            recording: finished,
            pane_title,
            path: default_recording_path(),
            redact: true,
            extra_terms: String::new(),
            error: None,
            preview,
            preview_dirty: false,
        });
    }

    pub(super) fn poll_recordings(&mut self, ctx: &egui::Context) {
        let ids: Vec<u64> = self.recordings.keys().copied().collect();
        let mut had_activity = false;
        for id in ids {
            if !self.tabs.has_pane(id) {
                // Closing a pane discards its unsaved in-memory recording.
                self.recordings.remove(&id);
                continue;
            }
            let Some(active) = self.recordings.get_mut(&id) else {
                continue;
            };
            while let Ok((at, bytes)) = active.output_rx.try_recv() {
                let elapsed = at.saturating_duration_since(active.started);
                active.recorder.record_output(elapsed, &bytes);
                had_activity = true;
            }
            let size = self
                .tabs
                .pane_mut(id)
                .map(|pane| pane.backend.terminal_size());
            if let Some((cols, rows)) = size {
                if (cols, rows) != active.last_size {
                    active.last_size = (cols, rows);
                    let elapsed = Instant::now().saturating_duration_since(active.started);
                    active.recorder.record_resize(elapsed, cols, rows);
                    had_activity = true;
                }
            }
        }
        if !self.recordings.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if had_activity {
            ctx.request_repaint();
        }
    }

    pub(super) fn show_recording_review(&mut self, ctx: &egui::Context) {
        if self.recording_review.is_none() {
            return;
        }
        let warn = self.theme.warn();
        let del = self.theme.del();
        let mut save = false;
        let mut discard = false;
        let mut saved_path: Option<PathBuf> = None;
        {
            let Some(review) = self.recording_review.as_mut() else {
                return;
            };
            if review.preview_dirty {
                let preview_options = RedactionOptions {
                    enabled: review.redact,
                    extra_terms: parse_extra_terms(&review.extra_terms),
                };
                review.preview = review
                    .recording
                    .preview(&preview_options, PREVIEW_MAX_CHARS);
                review.preview_dirty = false;
            }
            let preview = review.preview.clone();
            let truncated = review.recording.is_truncated();
            let captured_bytes = review.recording.captured_bytes();
            let event_count = review.recording.events().len();
            let title = review.pane_title.clone();
            let mut preview_changed = false;
            let layout = super::viewport::ModalLayout::new(ctx, 640.0);
            let modal =
                egui::Modal::new(egui::Id::unique("repterm-recording-review")).show(ctx, |ui| {
                    layout.begin(ui);
                    layout.body(ui, "recording-review-body", |ui| {
                        ui.strong(format!("Review terminal recording — {title}"));
                        ui.weak(format!(
                            "asciicast v2 · {event_count} events · {captured_bytes} bytes captured"
                        ));
                        if truncated {
                            ui.colored_label(
                                warn,
                                "Recording reached the size limit and later output was dropped.",
                            );
                        }
                        ui.add_space(4.0);
                        ui.label("Save file");
                        ui.add(
                            egui::TextEdit::singleline(&mut review.path)
                                .hint_text("~/session.cast"),
                        );
                        ui.weak(
                            "Stored only at the path you choose when you click Save. \
                         Unix permissions are 0600. Nothing is uploaded.",
                        );
                        preview_changed |= ui
                            .checkbox(
                                &mut review.redact,
                                "Redact credential-like output and custom terms before saving",
                            )
                            .changed();
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Additional terms to redact");
                            preview_changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut review.extra_terms)
                                        .hint_text("comma-separated, optional")
                                        .desired_width(180.0),
                                )
                                .changed();
                        });
                        ui.add_space(4.0);
                        ui.label("Preview (ANSI controls stripped; redaction shown as saved)");
                        egui::ScrollArea::vertical()
                            .max_height(280.0)
                            .show(ui, |ui| {
                                if preview.is_empty() {
                                    ui.weak("(no output captured)");
                                } else {
                                    ui.add(
                                        egui::Label::new(egui::RichText::new(preview).monospace())
                                            .wrap(),
                                    );
                                }
                            });
                        if let Some(error) = &review.error {
                            ui.colored_label(del, error);
                        }
                    });
                    super::viewport::ModalLayout::footer(ui, |ui| {
                        if ui.button("Save recording").clicked() {
                            save = true;
                        }
                        if ui.button("Discard").clicked() {
                            discard = true;
                        }
                    });
                });
            let _ = modal;
            if preview_changed {
                review.preview_dirty = true;
                ctx.request_repaint();
            }

            if save {
                let options = RedactionOptions {
                    enabled: review.redact,
                    extra_terms: parse_extra_terms(&review.extra_terms),
                };
                match parse_destination(&review.path) {
                    Ok(path) => {
                        let content = review.recording.to_asciicast(&options);
                        match recording::write_asciicast_file(&path, &content) {
                            Ok(()) => saved_path = Some(path),
                            Err(err) => {
                                review.error = Some(format!("Could not save recording: {err}"));
                            }
                        }
                    }
                    Err(message) => review.error = Some(message.to_owned()),
                }
            }
        }
        if discard {
            self.recording_review = None;
            ctx.request_repaint();
        } else if let Some(path) = saved_path {
            self.recording_review = None;
            self.recording_notice = Some((
                format!("Recording saved to {}", path.display()),
                Instant::now(),
            ));
            ctx.request_repaint();
        }
    }

    pub(super) fn show_recording_notice(&mut self, ctx: &egui::Context) {
        let Some((message, at)) = self.recording_notice.clone() else {
            return;
        };
        if at.elapsed().as_secs_f64() >= NOTICE_SECONDS {
            self.recording_notice = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        egui::Area::new(egui::Id::unique("repterm-recording-notice"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-14.0, 40.0))
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(ui.visuals().widgets.noninteractive.bg_fill)
                    .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.label(message);
                    });
            });
    }
}

fn default_recording_path() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let name = format!("repterm-recording-{seconds}.cast");
    match std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        Some(home) => PathBuf::from(home)
            .join(name)
            .to_string_lossy()
            .into_owned(),
        None => name,
    }
}

fn parse_destination(raw: &str) -> Result<PathBuf, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a file path before saving.");
    }
    if trimmed == "~" || trimmed.starts_with("~/") {
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .ok_or("HOME is not set; enter an absolute path.")?;
        let rest = trimmed.strip_prefix("~/").unwrap_or("");
        return Ok(PathBuf::from(home).join(rest));
    }
    Ok(PathBuf::from(trimmed))
}

#[cfg(test)]
mod tests {
    use super::{enqueue_output_chunk, parse_destination, OutputBudget};
    use std::sync::{mpsc, Mutex};

    #[test]
    fn empty_save_path_is_rejected() {
        assert!(parse_destination("   ").is_err());
    }

    #[test]
    fn output_budget_reserves_before_queueing_and_truncates_on_exhaustion() {
        let budget = OutputBudget::new(4);
        assert_eq!(budget.reserve(3), 3);
        assert!(!budget.is_truncated());
        assert_eq!(budget.reserve(3), 1);
        assert!(budget.is_truncated());
        assert_eq!(budget.reserve(1), 0);
    }

    #[test]
    fn output_queue_accepts_bursts_until_byte_budget_is_exhausted() {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let budget = OutputBudget::new(80);
        for index in 0..80u8 {
            enqueue_output_chunk(&tx, &budget, &[index]);
        }
        assert!(!budget.is_truncated());
        let received: Vec<_> = rx.try_iter().collect();
        assert_eq!(received.len(), 80);
        assert!(!received.iter().any(|(_, bytes)| bytes.is_empty()));
        enqueue_output_chunk(&tx, &budget, b"x");
        assert!(budget.is_truncated());
        assert_eq!(rx.try_iter().count(), 0);
    }

    #[test]
    fn output_queue_partially_accepts_chunk_at_budget_boundary() {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let budget = OutputBudget::new(5);
        enqueue_output_chunk(&tx, &budget, b"abc");
        assert!(!budget.is_truncated());
        enqueue_output_chunk(&tx, &budget, b"defg");
        assert!(budget.is_truncated());
        let received: Vec<Vec<u8>> = rx.try_iter().map(|(_, bytes)| bytes).collect();
        assert_eq!(received, vec![b"abc".to_vec(), b"de".to_vec()]);
        enqueue_output_chunk(&tx, &budget, b"more");
        assert_eq!(rx.try_iter().count(), 0);
    }
}
