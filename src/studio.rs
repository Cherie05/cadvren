use eframe::egui::{self, Color32, ColorImage, TextWrapMode, TextureHandle, TextureOptions};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_FALLBACK_FONT_BYTES: usize = 25 * 1024 * 1024;
const DEFAULT_CUT_THRESHOLD: f64 = 0.15;

struct Resources {
    last: Instant,
    monitor: cadvren::system::ResourceMonitor,
    data: Option<cadvren::system::Resources>,
}
impl Resources {
    fn new() -> Self {
        Self {
            last: Instant::now(),
            monitor: Default::default(),
            data: None,
        }
    }
    fn update(&mut self) {
        if self.last.elapsed() >= Duration::from_secs(1) {
            self.data = self.monitor.sample();
            self.last = Instant::now();
        }
    }
    fn label(&self) -> String {
        #[cfg(target_os = "linux")]
        {
            if let Some(r) = self.data {
                return format!(
                    "Engine {:.0} MiB / {:.0}% CPU · Total {:.0} MiB / {:.0}% CPU · {} children",
                    r.engine_rss_kib as f64 / 1024.0,
                    r.engine_cpu,
                    r.combined_rss_kib as f64 / 1024.0,
                    r.combined_cpu,
                    r.child_processes
                );
            }
            "Sampling CPU/RSS…".into()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self.data;
            "System CPU/RSS HUD: Linux only".into()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum JobStatus {
    Waiting,
    Running,
    Done {
        output_bytes: u64,
    },
    Cancelled,
    Failed {
        summary: String,
        raw_detail: String,
        output_existed_before: bool,
    },
}

struct Job {
    input: String,
    output: String,
    output_custom: bool,
    status: JobStatus,
    progress_text: String,
    progress_fraction: Option<f32>,
    total_frames: Option<u64>,
    media: Option<cadvren::MediaInfo>,
}

enum Event {
    Progress(usize, cadvren::Progress, bool),
    Total(usize, Option<u64>),
    Metadata(String, std::result::Result<cadvren::MediaInfo, String>),
    JobDone {
        index: usize,
        result: std::result::Result<u64, String>,
        cancelled: bool,
        output_existed_before: bool,
    },
    QueueDone {
        error: Option<String>,
        cancelled: bool,
    },
    Preview(
        String,
        u64,
        bool,
        bool,
        std::result::Result<cadvren::PreviewFrame, String>,
    ),
    PickedFiles(std::result::Result<Vec<String>, String>),
}

fn normalize_input_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return trimmed[1..trimmed.len() - 1].trim().to_string();
        }
    }
    trimmed.to_string()
}

fn canonical_key(path: &str) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

/// Strip noisy SVT-AV1 info banners and extract a concise root-cause line while retaining raw detail.
fn summarize_error(raw: &str) -> (String, String) {
    let full = raw.trim().to_string();
    if full.is_empty() {
        return ("Operation failed.".into(), String::new());
    }
    let meaningful: Vec<&str> = full
        .lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty()
                && !l.starts_with("Svt[info]:")
                && !l.starts_with("Svt[warn]: logical_processors")
                && !l.starts_with("AV1 encoder:")
        })
        .collect();
    let priority_keywords = [
        "only ",
        "invalid",
        "error",
        "could not",
        "failed",
        "not found",
        "mismatch",
        "unsupported",
        "must end",
        "permission",
        "denied",
        "cancelled",
        "canceled",
    ];
    let picked = meaningful
        .iter()
        .copied()
        .find(|line| {
            let low = line.to_ascii_lowercase();
            priority_keywords.iter().any(|kw| low.contains(kw))
        })
        .or_else(|| meaningful.first().copied())
        .unwrap_or(full.lines().next().unwrap_or("Operation failed."));
    let cleaned = picked.strip_prefix("cadvren: ").unwrap_or(picked).trim();
    (truncate_chars(cleaned, 160), full)
}

fn preset_default_cpu(preset: &str) -> f64 {
    match preset {
        "eco" => 25.0,
        "turbo" => 100.0,
        _ => 50.0,
    }
}

fn system_fallback_font_paths() -> &'static [&'static str] {
    #[cfg(target_os = "linux")]
    {
        &[
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansTelugu-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansDevanagari-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        ]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/System/Library/Fonts/SFNS.ttf",
            "/Library/Fonts/Arial.ttf",
        ]
    }
    #[cfg(windows)]
    {
        &[
            r"C:\Windows\Fonts\segoeui.ttf",
            r"C:\Windows\Fonts\Nirmala.ttf",
            r"C:\Windows\Fonts\arial.ttf",
        ]
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        &[]
    }
}

fn load_fallback_fonts(paths: &[&str], budget: usize) -> Vec<(String, Arc<egui::FontData>)> {
    let mut loaded = Vec::new();
    let mut used = 0usize;
    for path in paths {
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        let len = meta.len() as usize;
        if !meta.is_file() || len == 0 || used.saturating_add(len) > budget {
            continue;
        }
        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        let name = format!(
            "system_{}",
            Path::new(path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("fallback")
        );
        used += bytes.len();
        loaded.push((name, Arc::new(egui::FontData::from_owned(bytes))));
    }
    loaded
}

fn pick_files_os() -> std::result::Result<Vec<String>, String> {
    #[cfg(target_os = "linux")]
    {
        let zenity = Command::new("zenity")
            .args([
                "--file-selection",
                "--multiple",
                "--separator=\n",
                "--title=Select video files",
            ])
            .output();
        if let Ok(out) = zenity {
            if out.status.success() {
                let paths = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                return Ok(paths);
            }
            if out.status.code() == Some(1) {
                return Ok(Vec::new());
            }
        }
        let kdialog = Command::new("kdialog")
            .args(["--getopenfilename", "--multiple", "--separate-output", "."])
            .output();
        if let Ok(out) = kdialog {
            if out.status.success() {
                let paths = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                return Ok(paths);
            }
            if out.status.code() == Some(1) {
                return Ok(Vec::new());
            }
        }
        Err("No system file picker found (install zenity or kdialog) — drag-and-drop or paste a path.".into())
    }
    #[cfg(windows)]
    {
        let script = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object System.Windows.Forms.OpenFileDialog; $f.Multiselect = $true; if ($f.ShowDialog() -eq 'OK') { $f.FileNames -join \"`n\" }";
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .map_err(|_| {
                "No system file picker found — drag-and-drop or paste a path.".to_string()
            })?;
        if !out.status.success() {
            return Err("File picker failed — drag-and-drop or paste a path.".into());
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect())
    }
    #[cfg(target_os = "macos")]
    {
        let script = r#"POSIX path of (choose file with prompt "Select video file")"#;
        let out = Command::new("osascript")
            .args(["-e", script])
            .output()
            .map_err(|_| {
                "No system file picker found — drag-and-drop or paste a path.".to_string()
            })?;
        if !out.status.success() {
            return Ok(Vec::new());
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect())
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        Err(
            "No system file picker available on this platform — drag-and-drop or paste a path."
                .into(),
        )
    }
}

struct Studio {
    jobs: Vec<Job>,
    input: String,
    command: String,
    preset: String,
    cpu: f64,
    threads: usize,
    cut_threshold: f64,
    start_frame: u64,
    running: bool,
    control: Option<Arc<cadvren::Control>>,
    worker_handle: Option<std::thread::JoinHandle<()>>,
    close_confirm: bool,
    allow_close: bool,
    status: String,
    notice: Option<String>,
    selected: Option<usize>,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    preview_seconds: f64,
    preview_generation: u64,
    preview_in_flight: usize,
    preview_queued: bool,
    preview_output_missing: bool,
    preview_notice: Option<String>,
    before_dims: Option<(usize, usize)>,
    after_dims: Option<(usize, usize)>,
    metadata_queue: VecDeque<String>,
    metadata_in_flight: bool,
    picker_in_flight: bool,
    near_lossless: bool,
    include_audio: bool,
    output_format: String,
    sender: Sender<Event>,
    receiver: Receiver<Event>,
    before: Option<TextureHandle>,
    after: Option<TextureHandle>,
    resources: Resources,
}

impl Default for Studio {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            jobs: Vec::new(),
            input: String::new(),
            command: "enhance".into(),
            preset: "balanced".into(),
            cpu: 50.0,
            threads: 4,
            cut_threshold: DEFAULT_CUT_THRESHOLD,
            start_frame: 0,
            running: false,
            control: None,
            worker_handle: None,
            close_confirm: false,
            allow_close: false,
            status: "Ready.".into(),
            notice: None,
            selected: None,
            zoom: 1.0,
            pan_x: 0.5,
            pan_y: 0.5,
            preview_seconds: 0.0,
            preview_generation: 0,
            preview_in_flight: 0,
            preview_queued: false,
            preview_output_missing: false,
            preview_notice: None,
            before_dims: None,
            after_dims: None,
            metadata_queue: VecDeque::new(),
            metadata_in_flight: false,
            picker_in_flight: false,
            near_lossless: false,
            include_audio: true,
            output_format: "mkv".into(),
            sender,
            receiver,
            before: None,
            after: None,
            resources: Resources::new(),
        }
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        self.shutdown_active_job();
    }
}

impl Studio {
    fn shutdown_active_job(&mut self) {
        if let Some(control) = &self.control {
            control.cancel();
        }
        if let Some(handle) = self.worker_handle.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
        self.running = false;
        self.control = None;
    }

    fn effective_output_ext(&self) -> &str {
        if self.command == "encode" {
            "cvr"
        } else {
            &self.output_format
        }
    }

    fn is_cvr_output(&self) -> bool {
        self.effective_output_ext().eq_ignore_ascii_case("cvr")
    }

    fn is_y4m_output(&self) -> bool {
        self.effective_output_ext().eq_ignore_ascii_case("y4m")
    }

    fn is_custom_duty(&self) -> bool {
        (self.cpu - preset_default_cpu(&self.preset)).abs() > 0.01
    }

    fn sync_controls(&mut self) {
        if self.command == "encode" {
            self.output_format = "cvr".into();
        } else if self.command == "decode" && self.output_format.eq_ignore_ascii_case("cvr") {
            self.output_format = "mkv".into();
        }
        if !self.is_cvr_output() {
            self.near_lossless = false;
        }
        let target_ext = self.effective_output_ext().to_string();
        for job in &mut self.jobs {
            if job.status == JobStatus::Waiting && !job.output_custom {
                let mut path = PathBuf::from(&job.output);
                path.set_extension(&target_ext);
                job.output = path.to_string_lossy().into_owned();
            }
        }
    }

    fn clear_preview(&mut self) {
        self.before = None;
        self.after = None;
        self.before_dims = None;
        self.after_dims = None;
        self.preview_output_missing = false;
        self.preview_notice = None;
        self.preview_generation = self.preview_generation.wrapping_add(1);
    }

    fn add(&mut self, raw_path: String) {
        let path = normalize_input_path(&raw_path);
        if path.is_empty() {
            return;
        }
        let p = Path::new(&path);
        if !p.is_file() {
            self.notice = Some(format!("File not found: {path}"));
            return;
        }
        let key = canonical_key(&path);
        if self.jobs.iter().any(|j| canonical_key(&j.input) == key) {
            self.notice = Some(format!("Already queued: {path}"));
            return;
        }
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("video");
        let ext = self.effective_output_ext();
        let mut output = p.with_file_name(format!("{stem}_cadvren.{ext}"));
        let mut n = 2;
        while output.exists() || self.jobs.iter().any(|j| Path::new(&j.output) == output) {
            output = p.with_file_name(format!("{stem}_cadvren_{n}.{ext}"));
            n += 1;
        }
        let media_path = path.clone();
        self.jobs.push(Job {
            input: path,
            output: output.to_string_lossy().into_owned(),
            output_custom: false,
            status: JobStatus::Waiting,
            progress_text: String::new(),
            progress_fraction: None,
            total_frames: None,
            media: None,
        });
        self.selected = Some(self.jobs.len() - 1);
        self.preview_seconds = 0.0;
        self.pan_x = 0.5;
        self.pan_y = 0.5;
        self.clear_preview();
        self.notice = None;
        self.metadata_queue.push_back(media_path);
        self.pump_metadata();
    }

    fn remove_job(&mut self, index: usize) {
        if self.running || index >= self.jobs.len() {
            return;
        }
        self.jobs.remove(index);
        if let Some(sel) = self.selected {
            if sel == index {
                self.selected = None;
                self.clear_preview();
            } else if sel > index {
                self.selected = Some(sel - 1);
            }
        }
    }

    fn retry_job(&mut self, index: usize, delete_partial: bool) {
        if self.running {
            return;
        }
        let Some(job) = self.jobs.get_mut(index) else {
            return;
        };
        if delete_partial {
            if let JobStatus::Failed {
                output_existed_before: false,
                ..
            } = job.status
            {
                let out_path = Path::new(&job.output);
                if out_path.is_file() && canonical_key(&job.output) != canonical_key(&job.input) {
                    if let Err(e) = fs::remove_file(out_path) {
                        self.notice = Some(format!("Could not delete partial output: {e}"));
                        return;
                    }
                }
            }
        }
        if matches!(job.status, JobStatus::Cancelled | JobStatus::Failed { .. }) {
            job.status = JobStatus::Waiting;
            job.progress_text.clear();
            job.progress_fraction = None;
        }
    }

    fn clear_completed(&mut self) {
        if self.running {
            return;
        }
        let selected_input = self
            .selected
            .and_then(|i| self.jobs.get(i))
            .map(|j| j.input.clone());
        self.jobs
            .retain(|j| !matches!(j.status, JobStatus::Done { .. }));
        if let Some(input) = selected_input {
            self.selected = self.jobs.iter().position(|j| j.input == input);
            if self.selected.is_none() {
                self.clear_preview();
            }
        }
    }

    fn retry_failed_or_cancelled(&mut self) {
        if self.running {
            return;
        }
        for job in &mut self.jobs {
            if matches!(job.status, JobStatus::Cancelled | JobStatus::Failed { .. }) {
                job.status = JobStatus::Waiting;
                job.progress_text.clear();
                job.progress_fraction = None;
            }
        }
    }

    fn pump_metadata(&mut self) {
        if self.metadata_in_flight {
            return;
        }
        let Some(media_path) = self.metadata_queue.pop_front() else {
            return;
        };
        self.metadata_in_flight = true;
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let result = cadvren::media_info(&media_path).map_err(|e| e.to_string());
            let _ = sender.send(Event::Metadata(media_path, result));
        });
    }

    fn start_file_picker(&mut self) {
        if self.picker_in_flight {
            return;
        }
        self.picker_in_flight = true;
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let _ = sender.send(Event::PickedFiles(pick_files_os()));
        });
    }

    fn cached_total(job: &Job) -> Option<u64> {
        job.total_frames.or_else(|| {
            job.media.as_ref().and_then(|info| {
                info.frames.or_else(|| {
                    info.duration
                        .zip(info.fps)
                        .map(|(d, f)| (d * f).round() as u64)
                })
            })
        })
    }

    fn font_definitions() -> egui::FontDefinitions {
        let mut fonts = egui::FontDefinitions::default();
        let name = "ProggyForever".to_string();
        fonts.font_data.insert(
            name.clone(),
            Arc::new(egui::FontData::from_static(include_bytes!(
                "../assets/fonts/ProggyForever-Regular.ttf"
            ))),
        );
        let fallbacks = load_fallback_fonts(system_fallback_font_paths(), MAX_FALLBACK_FONT_BYTES);
        let mut prop_list = vec![name.clone()];
        let mut mono_list = vec![name];
        for (fb_name, fb_data) in fallbacks {
            fonts.font_data.insert(fb_name.clone(), fb_data);
            prop_list.push(fb_name.clone());
            mono_list.push(fb_name);
        }
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .splice(0..0, prop_list);
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .splice(0..0, mono_list);
        fonts
    }

    fn start(&mut self) {
        if self.running {
            return;
        }
        self.sync_controls();
        let jobs: Vec<_> = self
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| j.status == JobStatus::Waiting)
            .map(|(i, j)| (i, j.input.clone(), j.output.clone(), Self::cached_total(j)))
            .collect();
        if jobs.is_empty() {
            self.status = "Add videos or retry a job first.".into();
            return;
        }
        if jobs
            .iter()
            .any(|(_, _, output, _)| Path::new(output).exists())
        {
            self.status =
                "An output already exists. Choose a different output path before starting.".into();
            return;
        }
        let mut outputs = std::collections::HashSet::new();
        if jobs.iter().any(|(_, _, output, _)| !outputs.insert(output)) {
            self.status = "Each queued job needs a different output path.".into();
            return;
        }
        for (i, _, _, _) in &jobs {
            self.jobs[*i].status = JobStatus::Running;
            self.jobs[*i].progress_text = "Starting…".into();
            self.jobs[*i].progress_fraction = None;
        }
        let command = self.command.clone();
        let cpu = self.cpu;
        let threads = self.threads;
        let cut = self.cut_threshold;
        let start_frame = if command == "decode" {
            self.start_frame
        } else {
            0
        };
        let preset = match self.preset.as_str() {
            "eco" => cadvren::Preset::Eco,
            "turbo" => cadvren::Preset::Turbo,
            _ => cadvren::Preset::Balanced,
        };
        let near_lossless = self.near_lossless && self.is_cvr_output();
        let audio = self.include_audio && !self.is_y4m_output();
        let show_tiles = command == "upscale" || command == "enhance";
        let sender = self.sender.clone();
        let control = Arc::new(cadvren::Control::new(cpu));
        self.control = Some(control.clone());
        self.running = true;
        self.notice = None;
        self.status = "Processing queue…".into();
        let handle = std::thread::spawn(move || {
            let mut queue_error = None;
            let mut queue_cancelled = false;
            for (i, input, output, cached_total) in jobs {
                let total = cached_total.or_else(|| {
                    cadvren::media_info(&input).ok().and_then(|info| {
                        info.frames.or_else(|| {
                            info.duration
                                .zip(info.fps)
                                .map(|(d, f)| (d * f).round() as u64)
                        })
                    })
                });
                let _ = sender.send(Event::Total(i, total));
                let output_existed_before = Path::new(&output).exists();
                let mut last = Instant::now() - Duration::from_secs(1);
                let job_result = cadvren::run_job(
                    &command,
                    &input,
                    &output,
                    cadvren::JobSettings {
                        cpu,
                        cut,
                        threads,
                        preset,
                        near_lossless,
                        audio,
                        start_frame,
                        frames: None,
                    },
                    Some(control.clone()),
                    &mut |progress| {
                        if last.elapsed() >= Duration::from_millis(250) {
                            let _ = sender.send(Event::Progress(i, progress, show_tiles));
                            last = Instant::now();
                        }
                    },
                )
                .map_err(|e| e.to_string());
                let is_cancel = match &job_result {
                    Err(e) => e.to_ascii_lowercase().contains("cancelled"),
                    Ok(()) => false,
                };
                let failed = job_result.is_err();
                let result = match job_result {
                    Ok(()) => Ok(fs::metadata(&output).map_or(0, |m| m.len())),
                    Err(e) => {
                        if is_cancel {
                            queue_cancelled = true;
                        } else {
                            let (summary, _) = summarize_error(&e);
                            queue_error = Some(summary);
                        }
                        Err(e)
                    }
                };
                let _ = sender.send(Event::JobDone {
                    index: i,
                    result,
                    cancelled: is_cancel,
                    output_existed_before,
                });
                if failed {
                    break;
                }
            }
            let _ = sender.send(Event::QueueDone {
                error: queue_error,
                cancelled: queue_cancelled,
            });
        });
        self.worker_handle = Some(handle);
    }

    fn preview(&mut self) {
        if self.selected.is_none() {
            return;
        }
        if self.preview_in_flight > 0 {
            self.preview_queued = true;
            return;
        }
        let Some(i) = self.selected else {
            return;
        };
        self.clear_preview();
        let selected_input = self.jobs[i].input.clone();
        let selected_output = self.jobs[i].output.clone();
        let output_exists = Path::new(&selected_output).is_file();
        self.preview_output_missing = !output_exists;
        let generation = self.preview_generation;
        let seconds = self.preview_seconds;
        let zoom = self.zoom;
        let pan_x = self.pan_x;
        let pan_y = self.pan_y;
        let targets = [(false, selected_input.clone()), (true, selected_output)];
        for (after, path) in targets {
            if !Path::new(&path).is_file() {
                continue;
            }
            self.preview_in_flight += 1;
            let sender = self.sender.clone();
            let selected_input = selected_input.clone();
            std::thread::spawn(move || {
                let result = cadvren::preview_frame(&path, seconds, zoom, pan_x, pan_y)
                    .map_err(|e| e.to_string());
                let _ = sender.send(Event::Preview(
                    selected_input,
                    generation,
                    after,
                    zoom > 1.0,
                    result,
                ));
            });
        }
    }
}

impl eframe::App for Studio {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown_active_job();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Intercept window close while a job is running.
        if ctx.input(|i| i.viewport().close_requested()) && self.running && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_confirm = true;
        }

        // Keyboard shortcuts when not typing in a text field.
        if !ctx.wants_keyboard_input() {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                if self.close_confirm {
                    self.close_confirm = false;
                } else if self.running {
                    if let Some(control) = &self.control {
                        control.cancel();
                        self.status = "Cancelling after the current frame…".into();
                    }
                }
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Delete)) && !self.running {
                if let Some(sel) = self.selected {
                    self.remove_job(sel);
                }
            }
        }

        for file in ctx.input(|i| i.raw.dropped_files.clone()) {
            if let Some(path) = file.path {
                self.add(path.to_string_lossy().into_owned());
            }
        }

        while let Ok(event) = self.receiver.try_recv() {
            match event {
                Event::Metadata(path, result) => {
                    self.metadata_in_flight = false;
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.input == path) {
                        match result {
                            Ok(info) => {
                                job.total_frames = info.frames;
                                job.media = Some(info);
                            }
                            Err(e) => {
                                let (summary, _) = summarize_error(&e);
                                self.notice = Some(format!("Metadata probe: {summary}"));
                            }
                        }
                    }
                    self.pump_metadata();
                }
                Event::PickedFiles(result) => {
                    self.picker_in_flight = false;
                    match result {
                        Ok(paths) => {
                            for p in paths {
                                self.add(p);
                            }
                        }
                        Err(e) => self.notice = Some(e),
                    }
                }
                Event::Total(i, total) => {
                    if let Some(job) = self.jobs.get_mut(i) {
                        job.total_frames = total;
                    }
                }
                Event::Progress(i, p, show_tiles) => {
                    if let Some(job) = self.jobs.get_mut(i) {
                        let fps = p.frames as f64 / p.elapsed.as_secs_f64().max(0.001);
                        let eta = job
                            .total_frames
                            .filter(|total| *total > p.frames && fps > 0.0)
                            .map(|total| format!(" · ETA ~{:.0}s", (total - p.frames) as f64 / fps))
                            .unwrap_or_default();
                        let tiles = if show_tiles {
                            format!(
                                " · {:.1}% tiles reused",
                                100.0 * p.skipped_tiles as f64 / p.total_tiles.max(1) as f64
                            )
                        } else {
                            String::new()
                        };
                        job.progress_text = format!(
                            "{} frames · {:.1} fps · {} cuts{tiles}{eta}",
                            p.frames, fps, p.cuts
                        );
                        job.progress_fraction = job
                            .total_frames
                            .filter(|&t| t > 0)
                            .map(|t| (p.frames as f32 / t as f32).clamp(0.0, 1.0));
                    }
                }
                Event::JobDone {
                    index,
                    result,
                    cancelled,
                    output_existed_before,
                } => {
                    if let Some(job) = self.jobs.get_mut(index) {
                        job.progress_fraction = None;
                        job.progress_text.clear();
                        job.status = match result {
                            Ok(output_bytes) => JobStatus::Done { output_bytes },
                            Err(_) if cancelled => JobStatus::Cancelled,
                            Err(raw) => {
                                let (summary, raw_detail) = summarize_error(&raw);
                                JobStatus::Failed {
                                    summary,
                                    raw_detail,
                                    output_existed_before,
                                }
                            }
                        };
                    }
                }
                Event::QueueDone { error, cancelled } => {
                    self.running = false;
                    self.control = None;
                    if let Some(handle) = self.worker_handle.take() {
                        let _ = handle.join();
                    }
                    self.status = if cancelled {
                        "Queue cancelled.".into()
                    } else if let Some(err) = error {
                        format!("Queue stopped: {err}")
                    } else {
                        "Queue finished.".into()
                    };
                }
                Event::Preview(input, generation, after, is_zoomed, result) => {
                    self.preview_in_flight = self.preview_in_flight.saturating_sub(1);
                    if generation == self.preview_generation
                        && self
                            .selected
                            .and_then(|i| self.jobs.get(i))
                            .is_some_and(|job| job.input == input)
                    {
                        match result {
                            Ok(frame) => {
                                let dims = (frame.width, frame.height);
                                let image =
                                    ColorImage::from_rgb([frame.width, frame.height], &frame.rgb);
                                let options = if is_zoomed {
                                    TextureOptions::NEAREST
                                } else {
                                    TextureOptions::LINEAR
                                };
                                let tex = ctx.load_texture(
                                    if after { "after" } else { "before" },
                                    image,
                                    options,
                                );
                                if after {
                                    self.after = Some(tex);
                                    self.after_dims = Some(dims);
                                } else {
                                    self.before = Some(tex);
                                    self.before_dims = Some(dims);
                                }
                            }
                            Err(e) => {
                                let (summary, _) = summarize_error(&e);
                                self.preview_notice = Some(format!("Preview: {summary}"));
                            }
                        }
                    }
                    if self.preview_in_flight == 0 && self.preview_queued {
                        self.preview_queued = false;
                        self.preview();
                    }
                }
            }
        }

        self.resources.update();

        if self.close_confirm {
            egui::Window::new("Job running")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label("A job is still processing. Cancel it and exit?");
                    ui.horizontal(|ui| {
                        if ui.button("Cancel job & exit").clicked() {
                            if let Some(control) = &self.control {
                                control.cancel();
                            }
                            self.allow_close = true;
                            self.close_confirm = false;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("Keep running").clicked() {
                            self.close_confirm = false;
                        }
                    });
                });
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            // Header
            ui.horizontal_wrapped(|ui| {
                ui.heading("Cadvren Studio");
                ui.label("Offline CPU video engine");
                ui.label(
                    egui::RichText::new(self.resources.label())
                        .small()
                        .color(Color32::from_gray(170)),
                );
            });
            ui.separator();

            // Dismissible notice banner (never clobbers main job status bar)
            if let Some(msg) = self.notice.clone() {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(Color32::from_rgb(240, 190, 90), &msg);
                    if ui.small_button("Dismiss").clicked() {
                        self.notice = None;
                    }
                });
            }

            // Input bar
            ui.horizontal_wrapped(|ui| {
                ui.label("Video path");
                let edit_w = (ui.available_width() - 220.0).clamp(140.0, 620.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.input)
                        .desired_width(edit_w)
                        .hint_text("Drop video files or paste path…"),
                );
                let pressed_enter =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button("Add to queue").clicked() || pressed_enter {
                    let path = std::mem::take(&mut self.input);
                    self.add(path);
                }
                if ui
                    .add_enabled(!self.picker_in_flight, egui::Button::new("Browse…"))
                    .on_hover_text("Open system file picker (uses zenity/kdialog/OS dialog)")
                    .clicked()
                {
                    self.start_file_picker();
                }
            });

            // Process / Preset / Duty controls
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!self.running, |ui| {
                    let prev_cmd = self.command.clone();
                    egui::ComboBox::from_label("Process")
                        .selected_text(&self.command)
                        .show_ui(ui, |ui| {
                            for value in ["enhance", "upscale", "interpolate", "encode", "decode"] {
                                ui.selectable_value(&mut self.command, value.into(), value);
                            }
                        })
                        .response
                        .on_hover_text("Select operation: enhance (2x+2x), upscale, interpolate, CVR encode, or CVR decode");
                    if prev_cmd != self.command {
                        self.sync_controls();
                    }
                    ui.add(egui::Slider::new(&mut self.threads, 1..=16).text("Engine workers"))
                        .on_hover_text("Persistent tile worker threads; also caps FFmpeg threads");
                });
                let preset_label = if self.is_custom_duty() {
                    format!("Custom (based on {})", self.preset)
                } else {
                    self.preset.clone()
                };
                egui::ComboBox::from_label("Preset")
                    .selected_text(preset_label)
                    .show_ui(ui, |ui| {
                        for (name, cpu) in [("eco", 25.0), ("balanced", 50.0), ("turbo", 100.0)] {
                            if ui.selectable_label(self.preset == name, name).clicked() {
                                self.preset = name.into();
                                self.cpu = cpu;
                            }
                        }
                    })
                    .response
                    .on_hover_text("Governs CPU core reservation (eco/balanced reserve 2 CPUs when >=4 exist) and FFmpeg thread caps");
                ui.add(egui::Slider::new(&mut self.cpu, 1.0..=100.0).text("Duty %"))
                    .on_hover_text("Live cooperative worker duty-cycle target; adjusting away from preset shows Custom");
                if let Some(control) = &self.control {
                    control.set_cpu(self.cpu);
                }
            });

            // Output & mode-specific options
            ui.add_enabled_ui(!self.running, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let prev_fmt = self.output_format.clone();
                    let allowed: &[&str] = match self.command.as_str() {
                        "encode" => &["cvr"],
                        "decode" => &["mkv", "mp4", "webm", "y4m"],
                        _ => &["mkv", "mp4", "webm", "y4m", "cvr"],
                    };
                    egui::ComboBox::from_label("Output")
                        .selected_text(self.effective_output_ext())
                        .show_ui(ui, |ui| {
                            for &ext in allowed {
                                ui.selectable_value(&mut self.output_format, ext.into(), ext);
                            }
                        });
                    if prev_fmt != self.output_format {
                        self.sync_controls();
                    }

                    let is_cvr = self.is_cvr_output();
                    let near_resp = ui
                        .add_enabled(
                            is_cvr,
                            egui::Checkbox::new(
                                &mut self.near_lossless,
                                "Near-lossless CVR (>49 dB)",
                            ),
                        )
                        .on_hover_text(
                            "Quantize detail subbands only when PSNR >= 49.10 dB and strictly smaller than lossless (CVR output only)",
                        );
                    if near_resp.changed() && self.near_lossless {
                        self.output_format = "cvr".into();
                        self.sync_controls();
                    }

                    let is_y4m = self.is_y4m_output();
                    ui.add_enabled(
                        !is_y4m,
                        egui::Checkbox::new(&mut self.include_audio, "Copy audio"),
                    )
                    .on_hover_text(if is_y4m {
                        "Y4M is video-only and cannot carry audio"
                    } else {
                        "Copy compatible encoded audio streams from the input"
                    });

                    if matches!(self.command.as_str(), "interpolate" | "enhance") {
                        ui.add(
                            egui::Slider::new(&mut self.cut_threshold, 0.05..=0.50)
                                .text("Cut threshold"),
                        )
                        .on_hover_text("Normalized luma MAD threshold for holding the pre-cut frame (default 0.15)");
                    }
                    if self.command == "decode" {
                        ui.add(
                            egui::DragValue::new(&mut self.start_frame)
                                .range(0..=100_000_000)
                                .prefix("Start frame "),
                        )
                        .on_hover_text("Zero-based frame index to begin decoding (uses keyframe index on CVR v3/v4)");
                    }
                });
            });

            ui.separator();

            // Queue header + actions
            ui.horizontal_wrapped(|ui| {
                ui.heading("Queue");
                if ui
                    .add_enabled(!self.running, egui::Button::new("Start queue"))
                    .clicked()
                {
                    self.start();
                }
                if ui
                    .add_enabled(self.running, egui::Button::new("Cancel"))
                    .clicked()
                {
                    if let Some(control) = &self.control {
                        control.cancel();
                        self.status = "Cancelling after the current frame…".into();
                    }
                }
                let has_done = self
                    .jobs
                    .iter()
                    .any(|j| matches!(j.status, JobStatus::Done { .. }));
                let has_retryable = self
                    .jobs
                    .iter()
                    .any(|j| matches!(j.status, JobStatus::Cancelled | JobStatus::Failed { .. }));
                if ui
                    .add_enabled(!self.running && has_done, egui::Button::new("Clear completed"))
                    .clicked()
                {
                    self.clear_completed();
                }
                if ui
                    .add_enabled(
                        !self.running && has_retryable,
                        egui::Button::new("Retry failed/cancelled"),
                    )
                    .clicked()
                {
                    self.retry_failed_or_cancelled();
                }
                ui.label(&self.status);
            });

            let queue_max_h = (ctx.available_rect().height() * 0.28).clamp(110.0, 260.0);
            egui::ScrollArea::vertical()
                .id_salt("queue_scroll")
                .max_height(queue_max_h)
                .show(ui, |ui| {
                    if self.jobs.is_empty() {
                        ui.label(
                            egui::RichText::new(
                                "Drop video files here, paste a path, or click Browse…",
                            )
                            .color(Color32::from_gray(150)),
                        );
                        return;
                    }
                    let mut remove = None;
                    let mut retry: Option<(usize, bool)> = None;
                    let mut select_job: Option<usize> = None;
                    let mut action_notice: Option<String> = None;
                    for (i, job) in self.jobs.iter_mut().enumerate() {
                        ui.group(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .selectable_label(self.selected == Some(i), format!("{}", i + 1))
                                    .clicked()
                                    && self.selected != Some(i)
                                {
                                    select_job = Some(i);
                                }
                                let fname = PathBuf::from(&job.input)
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned();
                                ui.strong(fname);
                                match &job.status {
                                    JobStatus::Waiting => {
                                        ui.colored_label(Color32::from_gray(170), "Waiting");
                                    }
                                    JobStatus::Running => {
                                        ui.colored_label(
                                            Color32::from_rgb(100, 185, 255),
                                            &job.progress_text,
                                        );
                                    }
                                    JobStatus::Done { output_bytes } => {
                                        ui.colored_label(
                                            Color32::from_rgb(95, 210, 130),
                                            format!("Done ({})", format_bytes(*output_bytes)),
                                        );
                                        if ui.small_button("Play").clicked() {
                                            if let Err(e) = cadvren::system::play_media(&job.output)
                                            {
                                                action_notice = Some(e.to_string());
                                            }
                                        }
                                        if ui.small_button("Open folder").clicked() {
                                            if let Err(e) = cadvren::system::open_folder(
                                                Path::new(&job.output),
                                            ) {
                                                action_notice = Some(e.to_string());
                                            }
                                        }
                                    }
                                    JobStatus::Cancelled => {
                                        ui.colored_label(
                                            Color32::from_rgb(240, 195, 85),
                                            "Cancelled",
                                        );
                                        if !self.running && ui.small_button("Retry").clicked() {
                                            retry = Some((i, false));
                                        }
                                    }
                                    JobStatus::Failed {
                                        summary,
                                        output_existed_before,
                                        ..
                                    } => {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(format!("Failed: {summary}"))
                                                    .color(Color32::from_rgb(245, 110, 110)),
                                            )
                                            .wrap_mode(TextWrapMode::Truncate),
                                        );
                                        if !self.running {
                                            let partial_present = !*output_existed_before
                                                && Path::new(&job.output).is_file();
                                            if partial_present {
                                                if ui
                                                    .small_button("Delete partial & retry")
                                                    .clicked()
                                                {
                                                    retry = Some((i, true));
                                                }
                                            } else if ui.small_button("Retry").clicked() {
                                                retry = Some((i, false));
                                            }
                                        }
                                    }
                                }
                                if !self.running && ui.small_button("Remove").clicked() {
                                    remove = Some(i);
                                }
                            });

                            if job.status == JobStatus::Running {
                                let bar = match job.progress_fraction {
                                    Some(frac) => {
                                        egui::ProgressBar::new(frac).show_percentage().animate(true)
                                    }
                                    None => egui::ProgressBar::new(0.0)
                                        .text("Processing…")
                                        .animate(true),
                                };
                                ui.add(bar);
                            }

                            if let JobStatus::Failed { raw_detail, .. } = &job.status {
                                if !raw_detail.is_empty() {
                                    egui::CollapsingHeader::new("Details")
                                        .id_salt(("err_detail", i))
                                        .show(ui, |ui| {
                                            if ui.small_button("Copy error").clicked() {
                                                ctx.copy_text(raw_detail.clone());
                                            }
                                            egui::ScrollArea::vertical()
                                                .id_salt(("err_scroll", i))
                                                .max_height(120.0)
                                                .show(ui, |ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(raw_detail)
                                                                .monospace()
                                                                .small(),
                                                        )
                                                        .wrap(),
                                                    );
                                                });
                                        });
                                }
                            }

                            ui.horizontal(|ui| {
                                ui.label("Output");
                                let out_w = (ui.available_width() - 12.0).max(120.0);
                                let resp = ui.add_enabled(
                                    !self.running,
                                    egui::TextEdit::singleline(&mut job.output)
                                        .desired_width(out_w),
                                );
                                if resp.changed() {
                                    job.output_custom = true;
                                }
                            });
                        });
                    }
                    if let Some(i) = select_job {
                        self.selected = Some(i);
                        self.preview_seconds = 0.0;
                        self.pan_x = 0.5;
                        self.pan_y = 0.5;
                        self.clear_preview();
                    }
                    if let Some(msg) = action_notice {
                        self.notice = Some(msg);
                    }
                    if let Some((idx, del_partial)) = retry {
                        self.retry_job(idx, del_partial);
                    }
                    if let Some(i) = remove {
                        self.remove_job(i);
                    }
                });

            ui.separator();

            // Frame Inspector
            let mut trigger_preview = false;
            ui.horizontal_wrapped(|ui| {
                ui.heading("Frame inspector");
                if ui.button("Preview selected").clicked() {
                    trigger_preview = true;
                }
                let zoom_resp = ui
                    .add(egui::Slider::new(&mut self.zoom, 1.0..=4.0).text("Zoom"))
                    .on_hover_text(
                        "1.0x fits the whole frame (480x270). Above 1.0x extracts native-resolution pixel crops with nearest-neighbor sampling.",
                    );
                if zoom_resp.drag_stopped() {
                    trigger_preview = true;
                }
                if self.zoom > 1.0 {
                    let px_resp = ui.add(egui::Slider::new(&mut self.pan_x, 0.0..=1.0).text("Pan X"));
                    let py_resp = ui.add(egui::Slider::new(&mut self.pan_y, 0.0..=1.0).text("Pan Y"));
                    if px_resp.drag_stopped() || py_resp.drag_stopped() {
                        trigger_preview = true;
                    }
                }
                if self.preview_in_flight > 0 {
                    ui.colored_label(Color32::from_rgb(100, 185, 255), "Loading preview…");
                }
            });

            ui.horizontal_wrapped(|ui| {
                if let Some(info) = self
                    .selected
                    .and_then(|i| self.jobs.get(i))
                    .and_then(|j| j.media.as_ref())
                {
                    let max = info
                        .duration
                        .map(|d| (d - 1.0 / info.fps.unwrap_or(30.0)).max(0.0));
                    if let Some(max) = max {
                        let resp = ui.add(
                            egui::Slider::new(&mut self.preview_seconds, 0.0..=max)
                                .text("Position (s)"),
                        );
                        if resp.drag_stopped() {
                            trigger_preview = true;
                        }
                    } else {
                        ui.label("Duration unknown");
                        ui.add(
                            egui::DragValue::new(&mut self.preview_seconds)
                                .range(0.0..=86400.0)
                                .prefix("Position (s) "),
                        );
                    }
                } else {
                    ui.add(
                        egui::DragValue::new(&mut self.preview_seconds)
                            .range(0.0..=86400.0)
                            .prefix("Position (s) "),
                    );
                }
                if ui.button("Inspect position").clicked() {
                    trigger_preview = true;
                }
                if let Some(msg) = self.preview_notice.clone() {
                    ui.colored_label(Color32::from_rgb(240, 190, 90), &msg);
                    if ui.small_button("Dismiss").clicked() {
                        self.preview_notice = None;
                    }
                }
            });

            if trigger_preview {
                self.preview();
            }

            let pane_w = ((ui.available_width() - 24.0) / 2.0).max(200.0);
            let pane_h = ui.available_height().max(160.0);
            egui::ScrollArea::both().show(ui, |ui| {
                if self.selected.is_none() {
                    ui.label(
                        egui::RichText::new("Select a queued job and click Preview selected.")
                            .color(Color32::from_gray(150)),
                    );
                    return;
                }
                ui.horizontal_top(|ui| {
                    let mut pan_changed = false;
                    let entries = [
                        ("Before", &self.before, self.before_dims, false),
                        ("After", &self.after, self.after_dims, true),
                    ];
                    for (label, texture, dims, is_after) in entries {
                        ui.vertical(|ui| {
                            let caption = match dims {
                                Some((w, h)) if self.zoom > 1.0 => {
                                    format!("{label} ({w}x{h} native crop)")
                                }
                                Some((w, h)) => format!("{label} ({w}x{h} fit)"),
                                None => label.to_string(),
                            };
                            ui.label(caption);
                            if let Some(texture) = texture {
                                let size = texture.size_vec2();
                                let scale = (pane_w / size.x.max(1.0))
                                    .min((pane_h - 28.0).max(120.0) / size.y.max(1.0));
                                let draw_size = size * scale.max(0.1);
                                let resp = ui.add(
                                    egui::Image::new(texture)
                                        .fit_to_exact_size(draw_size)
                                        .sense(egui::Sense::drag()),
                                );
                                if self.zoom > 1.0 && resp.dragged() {
                                    let delta = resp.drag_delta();
                                    let sens = 1.0 / draw_size.x.max(100.0);
                                    self.pan_x = (self.pan_x - delta.x * sens).clamp(0.0, 1.0);
                                    self.pan_y = (self.pan_y - delta.y * sens).clamp(0.0, 1.0);
                                }
                                if self.zoom > 1.0 && resp.drag_stopped() {
                                    pan_changed = true;
                                }
                            } else if is_after && self.preview_output_missing {
                                ui.label(
                                    egui::RichText::new(
                                        "Output file not generated yet — run job first",
                                    )
                                    .color(Color32::from_gray(155)),
                                );
                            } else if self.preview_in_flight > 0 {
                                ui.label("Loading preview…");
                            } else {
                                ui.label(
                                    egui::RichText::new("No preview loaded.")
                                        .color(Color32::from_gray(150)),
                                );
                            }
                        });
                    }
                    if pan_changed {
                        self.preview();
                    }
                });
            });
        });

        ctx.request_repaint_after(Duration::from_millis(if self.running { 250 } else { 750 }));
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([700.0, 500.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Cadvren Studio",
        options,
        Box::new(|context| {
            context.egui_ctx.set_fonts(Studio::font_definitions());
            Ok(Box::new(Studio::default()))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let pid = std::process::id();
            let seq = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("cadvren-studio-test-{pid}-{seq}"));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn path(&self, name: &str) -> String {
            self.0.join(name).to_string_lossy().into_owned()
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn font_definitions_places_proggy_first_and_missing_fallbacks_are_safe() {
        let fonts = Studio::font_definitions();
        assert!(fonts.font_data.contains_key("ProggyForever"));
        assert_eq!(
            fonts
                .families
                .get(&egui::FontFamily::Proportional)
                .and_then(|v| v.first())
                .map(String::as_str),
            Some("ProggyForever")
        );
        assert_eq!(
            fonts
                .families
                .get(&egui::FontFamily::Monospace)
                .and_then(|v| v.first())
                .map(String::as_str),
            Some("ProggyForever")
        );
        assert!(load_fallback_fonts(&["/nonexistent/font.ttf"], 1024).is_empty());
    }

    #[test]
    fn summarize_error_strips_svt_banner_and_keeps_raw_detail() {
        let raw = "\
AV1 encoder: libsvtav1; preset: Balanced; thread request: 4\n\
cadvren: FFmpeg exited with exit status: 234: Svt[info]: ------\n\
Svt[info]: SVT [version]: SVT-AV1 Encoder Lib v2.3.0\n\
Svt[warn]: logical_processors will be deprecated in v3.0.\n\
[webm @ 0x1] Only VP8 or VP9 or AV1 video and Vorbis or Opus audio are supported for WebM.\n";
        let (summary, detail) = summarize_error(raw);
        assert!(
            summary.contains("Only VP8 or VP9 or AV1"),
            "summary={summary}"
        );
        assert!(!summary.contains("Svt[info]:"));
        assert!(detail.contains("SVT-AV1 Encoder Lib v2.3.0"));
    }

    #[test]
    fn normalize_and_canonical_dedup_work() {
        assert_eq!(normalize_input_path("  \"/tmp/a b.mp4\"  "), "/tmp/a b.mp4");
        assert_eq!(normalize_input_path("'/tmp/a b.mp4'"), "/tmp/a b.mp4");
        let dir = TempDir::new();
        let file = dir.path("clip.y4m");
        fs::write(&file, b"YUV4MPEG2 W2 H2 F24:1 Ip A0:0 C420jpeg\n").unwrap();
        let mut studio = Studio::default();
        studio.add(format!("  \"{file}\"  "));
        assert_eq!(studio.jobs.len(), 1);
        let dup = format!("{}/./clip.y4m", dir.0.display());
        studio.add(dup);
        assert_eq!(studio.jobs.len(), 1);
    }

    #[test]
    fn control_sync_preset_duty_and_clear_preview() {
        let dir = TempDir::new();
        let file = dir.path("clip.y4m");
        fs::write(&file, b"YUV4MPEG2 W2 H2 F24:1 Ip A0:0 C420jpeg\n").unwrap();
        let mut studio = Studio::default();
        studio.add(file.clone());
        assert!(studio.jobs[0].output.ends_with(".mkv"));
        let g1 = studio.preview_generation;

        // Switching Process to encode locks Output to cvr and updates waiting extension.
        studio.command = "encode".into();
        studio.sync_controls();
        assert_eq!(studio.effective_output_ext(), "cvr");
        assert!(studio.jobs[0].output.ends_with(".cvr"));

        // Enabling near-lossless under cvr, then switching to decode clears cvr and near-lossless.
        studio.near_lossless = true;
        studio.command = "decode".into();
        studio.sync_controls();
        assert_eq!(studio.effective_output_ext(), "mkv");
        assert!(!studio.near_lossless);
        assert!(studio.jobs[0].output.ends_with(".mkv"));

        // Preset vs Duty % custom indicator.
        studio.preset = "eco".into();
        studio.cpu = 25.0;
        assert!(!studio.is_custom_duty());
        studio.cpu = 80.0;
        assert!(studio.is_custom_duty());

        // Adding another job clears preview generation; removing clears selection and bumps gen.
        let file2 = dir.path("clip2.y4m");
        fs::write(&file2, b"YUV4MPEG2 W2 H2 F24:1 Ip A0:0 C420jpeg\n").unwrap();
        studio.add(file2);
        assert!(studio.preview_generation > g1);
        let g2 = studio.preview_generation;
        studio.remove_job(1);
        assert_eq!(studio.selected, None);
        assert!(studio.preview_generation > g2);
    }

    #[test]
    fn queue_handles_cancelled_failed_retry_and_lifecycle() {
        let dir = TempDir::new();
        let input = dir.path("clip.y4m");
        let y4m = b"YUV4MPEG2 W2 H2 F24:1 Ip A0:0 C420jpeg\nFRAME\n\x01\x02\x03\x04\x05\x06";
        fs::write(&input, y4m).unwrap();

        let mut studio = Studio::default();
        studio.start();
        assert!(!studio.running);
        assert!(studio.status.contains("Add videos"));

        studio.add(dir.path("missing.y4m"));
        assert!(studio.jobs.is_empty());
        assert!(studio.notice.as_deref().unwrap().contains("File not found"));

        studio.command = "encode".into();
        studio.sync_controls();
        studio.add(input.clone());
        assert_eq!(studio.jobs.len(), 1);
        assert_eq!(studio.selected, Some(0));
        assert!(studio.jobs[0].output.ends_with(".cvr"));

        // Cancelled & Failed jobs reset cleanly; Delete partial & retry removes only new partial file.
        studio.jobs[0].status = JobStatus::Cancelled;
        studio.retry_job(0, false);
        assert_eq!(studio.jobs[0].status, JobStatus::Waiting);

        let partial = dir.path("partial.cvr");
        fs::write(&partial, b"partial").unwrap();
        studio.jobs[0].output = partial.clone();
        studio.jobs[0].status = JobStatus::Failed {
            summary: "boom".into(),
            raw_detail: "boom".into(),
            output_existed_before: false,
        };
        studio.retry_job(0, true);
        assert_eq!(studio.jobs[0].status, JobStatus::Waiting);
        assert!(!Path::new(&partial).exists());

        // Cached media helper preference order: total_frames > media.frames > duration * fps.
        studio.jobs[0].media = Some(cadvren::MediaInfo {
            width: 2,
            height: 2,
            frames: None,
            duration: Some(2.5),
            fps: Some(24.0),
        });
        assert_eq!(Studio::cached_total(&studio.jobs[0]), Some(60));
        studio.jobs[0].media.as_mut().unwrap().frames = Some(42);
        assert_eq!(Studio::cached_total(&studio.jobs[0]), Some(42));
        studio.jobs[0].total_frames = Some(7);
        assert_eq!(Studio::cached_total(&studio.jobs[0]), Some(7));

        // Refuse to start when output already exists (custom output path preserved by sync_controls).
        let existing = dir.path("exists.y4m");
        fs::write(&existing, b"old").unwrap();
        studio.jobs[0].output = existing;
        studio.jobs[0].output_custom = true;
        studio.start();
        assert!(!studio.running);
        assert!(studio.status.contains("already exists"));

        // Refuse to start when two queued jobs share an output path.
        let input2 = dir.path("clip2.y4m");
        fs::write(&input2, y4m).unwrap();
        studio.add(input2);
        let shared = dir.path("shared.y4m");
        studio.jobs[0].output = shared.clone();
        studio.jobs[0].output_custom = true;
        studio.jobs[1].output = shared;
        studio.jobs[1].output_custom = true;
        studio.start();
        assert!(!studio.running);
        assert!(studio.status.contains("different output"));

        // Run a tiny pure-Rust upscale job to verify start/done lifecycle and cached total reuse.
        studio.jobs.truncate(1);
        studio.command = "upscale".into();
        studio.output_format = "y4m".into();
        studio.sync_controls();
        let output = dir.path("out.y4m");
        studio.jobs[0].output = output.clone();
        studio.jobs[0].output_custom = false;
        studio.jobs[0].total_frames = Some(1);
        studio.start();
        assert!(studio.running);
        assert!(studio.control.is_some());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_total = None;
        let mut finished = false;
        while Instant::now() < deadline && !finished {
            match studio.receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(Event::Total(0, total)) => saw_total = total,
                Ok(Event::QueueDone { error, cancelled }) => {
                    assert!(!cancelled);
                    assert!(error.is_none());
                    finished = true;
                }
                Ok(_) | Err(_) => {}
            }
        }
        assert!(finished);
        assert_eq!(saw_total, Some(1));
        assert!(Path::new(&output).is_file());
        studio.shutdown_active_job();
    }
}
