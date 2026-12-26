use eframe::egui::{self, ColorImage, TextureHandle};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    fn label(&self) -> Option<String> {
        self.data.map(|r| {
            format!(
                "Engine {:.0} MiB / {:.0}% CPU · Total {:.0} MiB / {:.0}% CPU · {} children",
                r.engine_rss_kib as f64 / 1024.0,
                r.engine_cpu,
                r.combined_rss_kib as f64 / 1024.0,
                r.combined_cpu,
                r.child_processes
            )
        })
    }
}
struct Job {
    input: String,
    output: String,
    status: String,
    total_frames: Option<u64>,
    media: Option<cadvren::MediaInfo>,
}
enum Event {
    Progress(usize, cadvren::Progress),
    Total(usize, Option<u64>),
    Metadata(String, std::result::Result<cadvren::MediaInfo, String>),
    Done(usize, std::result::Result<(), String>),
    Preview(String, u64, bool, std::result::Result<Vec<u8>, String>),
}
struct Studio {
    jobs: Vec<Job>,
    input: String,
    command: String,
    preset: String,
    cpu: f64,
    threads: usize,
    running: bool,
    control: Option<Arc<cadvren::Control>>,
    status: String,
    selected: Option<usize>,
    zoom: f32,
    preview_seconds: f64,
    preview_generation: u64,
    preview_in_flight: usize,
    preview_queued: bool,
    metadata_queue: VecDeque<String>,
    metadata_in_flight: bool,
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
            running: false,
            control: None,
            status: "Ready. Drop video files here or enter a path.".into(),
            selected: None,
            zoom: 1.0,
            preview_seconds: 0.0,
            preview_generation: 0,
            preview_in_flight: 0,
            preview_queued: false,
            metadata_queue: VecDeque::new(),
            metadata_in_flight: false,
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
impl Studio {
    fn add(&mut self, path: String) {
        let p = Path::new(&path);
        if !p.is_file() {
            self.status = format!("File not found: {path}");
            return;
        }
        if self.jobs.iter().any(|j| j.input == path) {
            return;
        }
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("video");
        let ext = if self.command == "encode" {
            "cvr"
        } else {
            &self.output_format
        };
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
            status: "Waiting".into(),
            total_frames: None,
            media: None,
        });
        self.selected = Some(self.jobs.len() - 1);
        self.preview_seconds = 0.0;
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.metadata_queue.push_back(media_path);
        self.pump_metadata();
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
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, name.clone());
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .insert(0, name);
        fonts
    }
    fn start(&mut self) {
        if self.running {
            return;
        }
        let jobs: Vec<_> = self
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| j.status == "Waiting")
            .map(|(i, j)| (i, j.input.clone(), j.output.clone(), Self::cached_total(j)))
            .collect();
        if jobs.is_empty() {
            self.status = "Add videos to the queue first.".into();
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
        let command = self.command.clone();
        let cpu = self.cpu;
        let threads = self.threads;
        let preset = match self.preset.as_str() {
            "eco" => cadvren::Preset::Eco,
            "turbo" => cadvren::Preset::Turbo,
            _ => cadvren::Preset::Balanced,
        };
        let near_lossless = self.near_lossless;
        let audio = self.include_audio;
        let sender = self.sender.clone();
        let control = Arc::new(cadvren::Control::new(cpu));
        self.control = Some(control.clone());
        self.running = true;
        self.status = "Processing queue…".into();
        std::thread::spawn(move || {
            let mut queue_result = Ok(());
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
                let mut last = Instant::now() - Duration::from_secs(1);
                let result = cadvren::run_job(
                    &command,
                    &input,
                    &output,
                    cadvren::JobSettings {
                        cpu,
                        threads,
                        preset,
                        near_lossless: near_lossless
                            && (command == "encode"
                                || Path::new(&output)
                                    .extension()
                                    .is_some_and(|s| s.eq_ignore_ascii_case("cvr"))),
                        audio,
                        ..Default::default()
                    },
                    Some(control.clone()),
                    &mut |progress| {
                        if last.elapsed() >= Duration::from_millis(250) {
                            let _ = sender.send(Event::Progress(i, progress));
                            last = Instant::now();
                        }
                    },
                )
                .map_err(|e| e.to_string());
                let failed = result.is_err();
                if let Err(error) = &result {
                    queue_result = Err(error.clone());
                }
                let _ = sender.send(Event::Done(i, result));
                if failed {
                    break;
                }
            }
            let _ = sender.send(Event::Done(usize::MAX, queue_result));
        });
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
        self.before = None;
        self.after = None;
        let selected_input = self.jobs[i].input.clone();
        self.preview_generation = self.preview_generation.wrapping_add(1);
        let generation = self.preview_generation;
        let seconds = self.preview_seconds;
        for (after, path) in [
            (false, self.jobs[i].input.clone()),
            (true, self.jobs[i].output.clone()),
        ] {
            if !Path::new(&path).is_file() {
                continue;
            }
            self.preview_in_flight += 1;
            let sender = self.sender.clone();
            let selected_input = selected_input.clone();
            std::thread::spawn(move || {
                let result = cadvren::preview_rgb(&path, seconds).map_err(|e| e.to_string());
                let _ = sender.send(Event::Preview(selected_input, generation, after, result));
            });
        }
    }
}
impl eframe::App for Studio {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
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
                            Err(e) => self.status = format!("Metadata: {e}"),
                        }
                    }
                    self.pump_metadata();
                }
                Event::Total(i, total) => {
                    if let Some(job) = self.jobs.get_mut(i) {
                        job.total_frames = total;
                    }
                }
                Event::Progress(i, p) => {
                    if let Some(job) = self.jobs.get_mut(i) {
                        let fps = p.frames as f64 / p.elapsed.as_secs_f64().max(0.001);
                        let eta = job
                            .total_frames
                            .filter(|total| *total > p.frames && fps > 0.0)
                            .map(|total| format!(" · ETA ~{:.0}s", (total - p.frames) as f64 / fps))
                            .unwrap_or_default();
                        job.status = format!(
                            "{} frames · {:.1} fps · {} cuts · {:.1}% tiles reused{}",
                            p.frames,
                            fps,
                            p.cuts,
                            100.0 * p.skipped_tiles as f64 / p.total_tiles.max(1) as f64,
                            eta
                        );
                    }
                }
                Event::Done(i, result) => {
                    if i == usize::MAX {
                        self.running = false;
                        self.control = None;
                        self.status = match result {
                            Ok(()) => "Queue finished.".into(),
                            Err(e) => format!("Queue stopped: {e}"),
                        };
                    } else if let Some(job) = self.jobs.get_mut(i) {
                        job.status = match result {
                            Ok(()) => "Done".into(),
                            Err(e) => format!("Error: {e}"),
                        };
                    }
                }
                Event::Preview(input, generation, after, result) => {
                    self.preview_in_flight = self.preview_in_flight.saturating_sub(1);
                    if generation == self.preview_generation
                        && self
                            .selected
                            .and_then(|i| self.jobs.get(i))
                            .is_some_and(|job| job.input == input)
                    {
                        match result {
                            Ok(rgb) => {
                                let image = ColorImage::from_rgb([480, 270], &rgb);
                                let tex = ctx.load_texture(
                                    if after { "after" } else { "before" },
                                    image,
                                    Default::default(),
                                );
                                if after {
                                    self.after = Some(tex)
                                } else {
                                    self.before = Some(tex)
                                }
                            }
                            Err(e) => self.status = e,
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
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Cadvren Studio");
                ui.label("Offline video enhancement");
                if let Some(info) = self.resources.label() {
                    ui.label(info);
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Video path");
                ui.text_edit_singleline(&mut self.input);
                if ui.button("Add to queue").clicked() {
                    let path = std::mem::take(&mut self.input);
                    self.add(path);
                }
            });
            ui.label("You can also drag and drop video files into this window.");
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!self.running, |ui| {
                    egui::ComboBox::from_label("Process")
                        .selected_text(&self.command)
                        .show_ui(ui, |ui| {
                            for value in ["enhance", "upscale", "interpolate", "encode", "decode"] {
                                ui.selectable_value(&mut self.command, value.into(), value);
                            }
                        });
                    ui.add(egui::Slider::new(&mut self.threads, 1..=16).text("Engine workers"));
                });
                egui::ComboBox::from_label("Preset")
                    .selected_text(&self.preset)
                    .show_ui(ui, |ui| {
                        for (name, cpu) in [("eco", 25.0), ("balanced", 50.0), ("turbo", 100.0)] {
                            if ui.selectable_label(self.preset == name, name).clicked() {
                                self.preset = name.into();
                                self.cpu = cpu;
                            }
                        }
                    });
                ui.add(egui::Slider::new(&mut self.cpu, 1.0..=100.0).text("Duty %"));
                if let Some(control) = &self.control {
                    control.set_cpu(self.cpu);
                }
            });
            ui.add_enabled_ui(!self.running, |ui| {
                ui.horizontal(|ui| {
                    let old = self.output_format.clone();
                    egui::ComboBox::from_label("Output")
                        .selected_text(&self.output_format)
                        .show_ui(ui, |ui| {
                            for ext in ["mkv", "mp4", "webm", "y4m", "cvr"] {
                                ui.selectable_value(&mut self.output_format, ext.into(), ext);
                            }
                        });
                    let changed = ui
                        .checkbox(&mut self.near_lossless, "Near-lossless CVR (>49 dB)")
                        .changed();
                    if changed && self.near_lossless {
                        self.output_format = "cvr".into();
                    }
                    ui.checkbox(&mut self.include_audio, "Copy audio");
                    if old != self.output_format {
                        for job in &mut self.jobs {
                            if job.status == "Waiting" {
                                let mut path = PathBuf::from(&job.output);
                                path.set_extension(if self.command == "encode" {
                                    "cvr"
                                } else {
                                    &self.output_format
                                });
                                job.output = path.to_string_lossy().into_owned();
                            }
                        }
                    }
                });
            });
            ui.separator();
            ui.heading("Queue");
            egui::ScrollArea::vertical()
                .max_height(180.0)
                .show(ui, |ui| {
                    let mut remove = None;
                    for (i, job) in self.jobs.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(self.selected == Some(i), format!("{}", i + 1))
                                .clicked()
                            {
                                if self.selected != Some(i) {
                                    self.before = None;
                                    self.after = None;
                                    self.preview_seconds = 0.0;
                                    self.preview_generation =
                                        self.preview_generation.wrapping_add(1);
                                }
                                self.selected = Some(i);
                            }
                            ui.label(
                                PathBuf::from(&job.input)
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy(),
                            );
                            ui.label(&job.status);
                            if !self.running && ui.small_button("Remove").clicked() {
                                remove = Some(i);
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Output");
                            ui.add_enabled(
                                !self.running,
                                egui::TextEdit::singleline(&mut job.output).desired_width(550.0),
                            );
                        });
                    }
                    if let Some(i) = remove {
                        self.jobs.remove(i);
                        self.selected = None;
                    }
                });
            ui.horizontal(|ui| {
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
                if ui.button("Preview selected").clicked() {
                    self.preview();
                }
                ui.label(&self.status);
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.heading("Frame inspector");
                ui.add(egui::Slider::new(&mut self.zoom, 1.0..=4.0).text("Zoom"));
            });
            ui.horizontal(|ui| {
                if let Some(info) = self
                    .selected
                    .and_then(|i| self.jobs.get(i))
                    .and_then(|j| j.media.as_ref())
                {
                    let max = info
                        .duration
                        .map(|d| (d - 1.0 / info.fps.unwrap_or(30.0)).max(0.0));
                    if let Some(max) = max {
                        ui.add(
                            egui::Slider::new(&mut self.preview_seconds, 0.0..=max)
                                .text("Position (s)"),
                        );
                    } else {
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
                    self.preview();
                }
            });
            egui::ScrollArea::both().show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    for (label, texture) in [("Before", &self.before), ("After", &self.after)] {
                        ui.vertical(|ui| {
                            ui.label(label);
                            if let Some(texture) = texture {
                                ui.add(egui::Image::new(texture).fit_to_exact_size(egui::vec2(
                                    480.0 * self.zoom,
                                    270.0 * self.zoom,
                                )));
                            }
                        });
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
    use std::fs;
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
    fn font_definitions_places_proggy_first() {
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
    }

    #[test]
    fn queue_handles_missing_duplicates_cached_media_and_start_guards() {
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
        assert!(studio.status.contains("File not found"));

        studio.command = "encode".into();
        studio.add(input.clone());
        assert_eq!(studio.jobs.len(), 1);
        assert_eq!(studio.selected, Some(0));
        assert!(studio.jobs[0].output.ends_with(".cvr"));

        // Duplicate input is ignored.
        studio.add(input.clone());
        assert_eq!(studio.jobs.len(), 1);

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

        // Refuse to start when output already exists.
        let existing = dir.path("exists.y4m");
        fs::write(&existing, b"old").unwrap();
        studio.jobs[0].output = existing;
        studio.start();
        assert!(!studio.running);
        assert!(studio.status.contains("already exists"));

        // Refuse to start when two queued jobs share an output path.
        let input2 = dir.path("clip2.y4m");
        fs::write(&input2, y4m).unwrap();
        studio.add(input2);
        let shared = dir.path("shared.y4m");
        studio.jobs[0].output = shared.clone();
        studio.jobs[1].output = shared;
        studio.start();
        assert!(!studio.running);
        assert!(studio.status.contains("different output"));

        // Run a tiny pure-Rust upscale job to verify start/done lifecycle and cached total reuse.
        studio.jobs.truncate(1);
        studio.command = "upscale".into();
        let output = dir.path("out.y4m");
        studio.jobs[0].output = output.clone();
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
                Ok(Event::Done(usize::MAX, res)) => {
                    res.unwrap();
                    finished = true;
                }
                Ok(_) | Err(_) => {}
            }
        }
        assert!(finished);
        assert_eq!(saw_total, Some(1));
        assert!(Path::new(&output).is_file());
    }
}
