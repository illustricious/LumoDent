//! Acquisition screen: the patient, the X-ray generator settings the
//! reference shows beside the capture area (DC/AC, kV, mA), and the sensor.
//! A sensor is either a real NanoPix-E found on the USB bus (src/usb)
//! or the built-in simulator (src/simulator.rs); both run the same sensor_io
//! protocol on a worker thread that waits for X-rays and reads the frame.

use super::{section, t, teeth, theme, App};
use eframe::egui::{self, vec2, Ui};
use lumodent::usb::{self as sensor_usb, Found};
use lumodent::postprocess::{self, Preference};
use lumodent::settings::{KV, MA_AC, MA_DC};
use lumodent::usb_sensor::{self, Dose, Sensor, Transport};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

/// What the sensor reported about itself when it was opened.
#[derive(Clone, Debug, PartialEq)]
pub struct Details {
    pub model: String,
    pub serial: String,
    pub firmware: [String; 2],
    /// USB vendor and product ID (none for the simulator).
    pub usb: Option<(u16, u16)>,
    pub width: u16,
    pub height: u16,
    pub bits: u8,
    pub generation: u8,
    pub hdr_mode: u8,
}

/// The model: NanoPix-E by its product ID (0x44), the others (NanoPix 1, 1.5,
/// 2) by the frame size the sensor reports, like JudgeSensorSize; a size a few
/// border rows off still matches the nearest model.
pub fn model_name(product: u16, width: usize, height: usize, simulated: bool) -> String {
    let gap = |m: &lumodent::sensor::SensorModel| {
        (m.width.abs_diff(width) + m.height.abs_diff(height)).min(m.width.abs_diff(height) + m.height.abs_diff(width))
    };
    let by_size = lumodent::sensor::MODELS.iter().min_by_key(|m| gap(m)).filter(|m| gap(m) < 200);
    let base = match (product, by_size) {
        (0x44, _) => "NanoPix-E".to_string(),
        (_, Some(m)) => m.name.to_string(),
        (p, None) => format!("NanoPix (0x{p:02X})"),
    };
    if simulated { format!("{base} ({})", t("Simulator")) } else { base }
}

pub enum Event {
    Connected(Details),
    Status(&'static str),
    /// Dark level and current level of a NanoPix-E, for sensor.log.
    Level { level: i32, baseline: i32, threshold: i32, generation: u8, error: Option<usb_sensor::SensorError> },
    Frame { raw: Vec<u8>, width: usize, height: usize, serial: String },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Simulator,
    Usb(Found),
    /// NanoPix 1 / 1.5 / 2 behind an FTDI USB FIFO (src/ftdi.rs, src/finnoray.rs).
    Ftdi(lumodent::ftdi::Device),
}

/// Runs a NanoPix 1 / 1.5 / 2 session and turns its reports into events.
fn ftdi_worker(port: lumodent::ftdi::Port, device: lumodent::ftdi::Device, aed: lumodent::finnoray::Aed, flag: Arc<AtomicBool>, tx: std::sync::mpsc::Sender<Event>) {
    use lumodent::finnoray::Report;
    let stop = || flag.load(Ordering::SeqCst);
    let serial = device.serial.clone();
    let mut report = |r: Report| {
        let e = match r {
            Report::Connected => Event::Connected(Details {
                model: if device.description.is_empty() { "NanoPix".into() } else { device.description.clone() },
                serial: serial.clone(),
                firmware: [String::new(), String::new()],
                usb: Some((device.vendor, device.product)),
                width: 0,
                height: 0,
                bits: 16,
                generation: 0,
                hdr_mode: 0,
            }),
            Report::Configured(None) => Event::Status("Sensor settings could not be read; using the sensor's own."),
            Report::Configured(Some(_)) | Report::Ready => Event::Status("Ready for exposure"),
            Report::Reading => Event::Status("Reading image..."),
            Report::Frame { width, height, pixels } => Event::Frame {
                raw: pixels.iter().flat_map(|p| p.to_be_bytes()).collect(),
                width,
                height,
                serial: serial.clone(),
            },
            Report::Failed(e) => Event::Failed(e),
        };
        let _ = tx.send(e);
    };
    lumodent::finnoray::run(port, aed, &stop, &mut report);
}

pub struct Capture {
    pub devices: Vec<Found>,
    pub searched: bool,
    last_search: Option<std::time::Instant>,
    /// A search running on a worker thread: enumerating USB devices through
    /// SetupAPI can take tens of milliseconds, too long for the UI thread.
    pending: Option<Receiver<(Vec<Found>, Vec<lumodent::ftdi::Device>)>>,
    pub ftdi: Vec<lumodent::ftdi::Device>,
    /// The AED settings sent to a NanoPix 1 / 1.5 / 2 when it connects.
    pub aed: Option<lumodent::finnoray::Aed>,
    /// Whether the running session is an FTDI sensor (it is reconnected
    /// when the generator settings change, to send them).
    pub ftdi_session: bool,
    /// Devices that failed to connect this session (path or FTDI serial).
    /// Any FTDI chip has VID 0403 (USB-serial adapters too), so one that does
    /// not answer like a sensor is not opened again every two seconds.
    pub rejected: Vec<String>,
    current: Option<String>,
    pub details: Option<Details>,
    rx: Option<Receiver<Event>>,
    stop: Option<Arc<AtomicBool>>,
    /// Capture was pressed: waiting for the exposure of the picked tooth.
    pub armed: bool,
    /// Go on to the next picked tooth after each image (else one at a time).
    pub continuous: bool,
    /// Study source: images come from files instead of the sensor.
    pub from_file: bool,
    /// Last status written to sensor.log, so polling does not fill it.
    logged: String,
    /// Tooth and average value of the last shot, for the exposure rating.
    pub dose: Option<(Option<teeth::Spot>, u32)>,
    /// Image Preference applied to new images; None keeps them unfiltered.
    pub preference: Option<Preference>,
    /// Smart Contrast, 1..=5.
    pub smart_contrast: u8,
    /// Folder with the connected sensor's offset, gain and pixel map files.
    pub calibration: Option<std::path::PathBuf>,
    /// The simulator's exposure switch.
    pub exposure: Option<Arc<AtomicBool>>,
    pub connected: Option<String>,
    pub status: String,
    pub captured: usize,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            devices: Vec::new(),
            searched: false,
            last_search: None,
            pending: None,
            ftdi: Vec::new(),
            aed: None,
            ftdi_session: false,
            rejected: Vec::new(),
            current: None,
            details: None,
            rx: None,
            stop: None,
            armed: false,
            continuous: false,
            from_file: false,
            logged: String::new(),
            dose: None,
            preference: Some(Preference::default()),
            smart_contrast: postprocess::DEFAULT_LEVEL,
            calibration: None,
            exposure: None,
            connected: None,
            status: String::new(),
            captured: 0,
        }
    }
}

impl Capture {
    pub fn running(&self) -> bool {
        self.rx.is_some()
    }

    /// Starts looking for sensors bound to the NanoPix driver, off the UI thread.
    fn search(&mut self) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send((sensor_usb::find_sensors(), lumodent::ftdi::list()));
        });
        self.pending = Some(rx);
        self.last_search = Some(std::time::Instant::now());
    }

    /// Searches every two seconds while nothing is connected and connects to
    /// the first sensor found, as the reference does.
    pub fn auto_connect(&mut self) {
        if self.running() {
            return;
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok((devices, ftdi)) => {
                    self.pending = None;
                    self.devices = devices;
                    self.ftdi = ftdi;
                    self.searched = true;
                    // A device that was unplugged gets another try when it returns.
                    let present: Vec<&String> = self.devices.iter().map(|f| &f.path).chain(self.ftdi.iter().map(|d| &d.serial)).collect();
                    self.rejected.retain(|id| present.contains(&id));
                    let rejected = self.rejected.clone();
                    if let Some(found) = self.devices.iter().find(|f| !rejected.contains(&f.path)).cloned() {
                        self.start(Source::Usb(found));
                    } else if let Some(d) = self.ftdi.iter().find(|d| !rejected.contains(&d.serial)).cloned() {
                        self.start(Source::Ftdi(d));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => self.pending = None,
            }
        } else if self.last_search.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
            self.search();
        }
    }

    pub fn start(&mut self, source: Source) {
        self.disconnect();
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        self.current = match &source {
            Source::Simulator => None,
            Source::Usb(f) => Some(f.path.clone()),
            Source::Ftdi(d) => Some(d.serial.clone()),
        };
        if let Source::Ftdi(device) = &source {
            let port = match lumodent::ftdi::Port::open(&device.serial) {
                Ok(p) => p,
                Err(e) => {
                    self.status = e;
                    return;
                }
            };
            self.status = t("Connecting...").into();
            let aed = self.aed.unwrap_or_else(|| lumodent::finnoray::Aed::from_preferences(true, 0, 0));
            let (device, flag) = (device.clone(), stop.clone());
            std::thread::spawn(move || ftdi_worker(port, device, aed, flag, tx));
            self.rx = Some(rx);
            self.stop = Some(stop);
            self.ftdi_session = true;
            return;
        }
        let transport: Result<Box<dyn Transport + Send>, String> = match &source {
            Source::Ftdi(_) => unreachable!(),
            Source::Simulator => {
                let (sim, exposure) = lumodent::simulator::Simulator::new();
                self.exposure = Some(exposure);
                Ok(Box::new(sim))
            }
            Source::Usb(found) => sensor_usb::open(found),
        };
        let transport = match transport {
            Ok(t) => t,
            Err(e) => {
                self.status = e;
                return;
            }
        };
        self.status = t("Connecting...").into();
        let usb = match &source {
            Source::Simulator | Source::Ftdi(_) => None,
            Source::Usb(f) => Some((f.vendor, f.product)),
        };
        let flag = stop.clone();
        std::thread::spawn(move || {
            let Some(mut sensor) = Sensor::open(transport) else {
                let _ = tx.send(Event::Failed(t("The sensor did not answer.").into()));
                return;
            };
            sensor.set_threshold(usb_sensor::DEFAULT_THRESHOLD);
            let (w, h) = (sensor.info.width as usize, sensor.info.height as usize);
            let _ = tx.send(Event::Connected(Details {
                model: model_name(sensor.info.product, sensor.info.width as usize, sensor.info.height as usize, usb.is_none()),
                serial: sensor.info.serial.clone(),
                firmware: sensor.firmware.clone(),
                usb,
                width: sensor.info.width,
                height: sensor.info.height,
                bits: sensor.image_bits,
                generation: sensor.generation,
                hdr_mode: sensor.hdr_mode,
            }));
            let mut reported: Option<std::time::Instant> = None;
            while !flag.load(Ordering::SeqCst) {
                // sensor_io's pacing: the older sensors collect for half a
                // second before each look, the newer ones are read back to back.
                std::thread::sleep(Duration::from_millis(if sensor.generation == 2 { 20 } else { 500 }));
                let detected = sensor.xray_detected();
                // About every five seconds, and at each exposure.
                if detected || reported.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
                    reported = Some(std::time::Instant::now());
                    let _ = tx.send(Event::Level { level: sensor.level, baseline: sensor.baseline, threshold: sensor.threshold, generation: sensor.generation, error: sensor.last_error });
                }
                if detected {
                    let _ = tx.send(Event::Status("Reading image..."));
                    // NanoPix waits this long after the trigger, so the whole
                    // exposure is on the sensor before it is read out.
                    std::thread::sleep(Duration::from_millis(500));
                    match sensor.load_raw_image() {
                        Some(raw) => {
                            let _ = tx.send(Event::Frame { raw, width: w, height: h, serial: sensor.info.serial.clone() });
                        }
                        None => {
                            let _ = tx.send(Event::Status("Image acquisition failed"));
                        }
                    }
                } else {
                    use usb_sensor::SensorError::{BulkFailed, ReadFailed, WriteFailed};
                    // A sensor that stopped answering is not ready.
                    let broken = matches!(sensor.last_error, Some(BulkFailed | ReadFailed | WriteFailed));
                    let _ = tx.send(Event::Status(if broken { "The sensor is not responding to the computer." } else { "Ready for exposure" }));
                }
            }
            sensor.close();
        });
        self.rx = Some(rx);
        self.stop = Some(stop);
    }

    pub fn disconnect(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::SeqCst);
        }
        self.rx = None;
        self.ftdi_session = false;
        self.exposure = None;
        self.connected = None;
        self.details = None;
        self.calibration = None;
        self.armed = false;
        self.status.clear();
    }

    fn poll(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        if let Some(rx) = &self.rx {
            while let Ok(e) = rx.try_recv() {
                out.push(e);
            }
        }
        out
    }
}

impl App {
    /// Appends a line to `sensor.log` in the data folder: what to send when a
    /// real sensor does not capture. Starts over above 1 MB.
    fn sensor_log(&self, line: &str) {
        use std::io::Write;
        let path = self.ws.data.join("sensor.log");
        let big = std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).write(true).append(!big).truncate(big).open(&path) {
            let _ = writeln!(f, "{} {line}", lumodent::dates::local_timestamp());
        }
    }

    /// Looks for the connected sensor's calibration and keeps a copy in the
    /// data folder. The simulator has none.
    fn find_calibration(&mut self) {
        let Some(d) = self.capture.details.clone() else { return };
        if d.usb.is_none() {
            return;
        }
        let own = self.ws.data.join("calibration");
        let hdr = d.hdr_mode != 0;
        let found = lumodent::hdr::calibration_candidates(&own).into_iter().find(|dir| lumodent::hdr::has_calibration(dir, &d.serial, hdr));
        self.capture.calibration = found.map(|dir| self.keep_calibration(dir, &d.serial));
        self.sensor_log(&format!("calibration: {:?}", self.capture.calibration));
    }

    /// Copies a found calibration into the data folder; the source is used
    /// as it is when the copy fails.
    fn keep_calibration(&mut self, from: std::path::PathBuf, serial: &str) -> std::path::PathBuf {
        let own = self.ws.data.join("calibration");
        if from == own {
            return own;
        }
        match lumodent::hdr::copy_calibration(&from, &own, serial) {
            Ok(_) => own,
            Err(e) => {
                self.sensor_log(&format!("calibration copy from {from:?} failed: {e}"));
                from
            }
        }
    }

    /// "Choose Calibration Folder": the folder itself, or one holding
    /// `calibration13` (the NanoPix program folder or its disc).
    fn pick_calibration(&mut self) {
        let Some(d) = self.capture.details.clone() else { return };
        let Some(picked) = (self.hooks.pick_folder)() else { return };
        let hdr = d.hdr_mode != 0;
        match [picked.join("calibration13"), picked].into_iter().find(|dir| lumodent::hdr::has_calibration(dir, &d.serial, hdr)) {
            Some(dir) => {
                self.capture.calibration = Some(self.keep_calibration(dir, &d.serial));
                self.sensor_log(&format!("calibration chosen: {:?}", self.capture.calibration));
            }
            None => self.capture.status = format!("{} {}", t("No calibration files for sensor"), d.serial),
        }
    }

    /// Handles what the sensor thread reported: a captured frame is saved
    /// for the acquisition patient.
    fn capture_events(&mut self) {
        for event in self.capture.poll() {
            match event {
                Event::Connected(d) => {
                    self.sensor_log(&format!("connected: {d:?}"));
                    self.capture.connected = Some(format!("{}  SN {}", d.model, d.serial));
                    self.capture.details = Some(d);
                    self.find_calibration();
                }
                Event::Status(s) => {
                    if self.capture.logged != s {
                        self.capture.logged = s.into();
                        self.sensor_log(s);
                    }
                    self.capture.status = t(s).into();
                }
                Event::Level { level, baseline, threshold, generation, error } => {
                    self.sensor_log(&format!("level {level}, dark {baseline}, threshold {threshold}, generation {generation}, last {error:?}"));
                }
                Event::Failed(e) => {
                    self.sensor_log(&format!("failed: {e}"));
                    // Failing before it identified itself: not a sensor (or not
                    // one we speak to); skip it until it is unplugged.
                    if self.capture.connected.is_none() {
                        if let Some(id) = self.capture.current.take() {
                            self.capture.rejected.push(id);
                        }
                    }
                    self.capture.disconnect();
                    self.capture.status = e;
                }
                Event::Frame { raw, width, height, serial } => {
                    let hdr = self.capture.details.as_ref().is_some_and(|d| d.hdr_mode != 0);
                    let cal = self.capture.calibration.as_deref().map(|dir| (dir, serial.as_str(), hdr));
                    self.sensor_log(&format!("frame {width}x{height}, {} bytes, calibration {cal:?}", raw.len()));
                    // The last frame as the sensor sent it, to send along with
                    // sensor.log when an image looks wrong.
                    if let Err(e) = std::fs::write(self.ws.data.join("last_frame.raw"), &raw) {
                        self.sensor_log(&format!("last_frame.raw not written: {e}"));
                    }
                    let e_series = !self.capture.ftdi_session;
                    let filter = self.capture.preference.map(|p| (p, self.capture.smart_contrast, e_series));
                    self.sensor_log(&format!("filter {filter:?}"));
                    let usb_sensor::Developed { image, failed, average } = usb_sensor::frame_to_image(&raw, width, height, cal, filter);
                    if let Some(e) = failed {
                        self.sensor_log(&format!("calibration failed: {e:?}"));
                    }
                    self.sensor_log(&format!("average {average}: {}", Dose::of(average).label()));
                    let Some(patient) = self.acquisition_patient.clone() else { continue };
                    let tooth = self.teeth.next();
                    // An exposure is kept even when Capture was not pressed:
                    // the patient already received the dose.
                    let saved = self.ws.save_capture(&patient, &image, tooth.map(teeth::label).as_deref());
                    if self.check(saved).is_some() {
                        if let Some(tooth) = tooth {
                            self.teeth.mark_done(tooth);
                        }
                        self.capture.captured += 1;
                        self.capture.dose = Some((tooth, average));
                        self.teeth.images = None;
                        self.capture.armed = self.capture.armed && self.capture.continuous && self.teeth.next().is_some();
                        self.capture.status = t("Image saved. Open the Viewer to see it.").into();
                    }
                }
            }
        }
    }

    /// Reads the latest image of every tooth of the patient for the layout.
    fn load_slots(&mut self, ctx: &egui::Context) {
        if self.teeth.images.is_some() {
            return;
        }
        let mut images = std::collections::HashMap::new();
        if let Some(patient) = self.acquisition_patient.clone() {
            let studies = self.ws.studies(&patient);
            // Oldest first, so a retake replaces the earlier image.
            for study in self.check(studies).unwrap_or_default() {
                let Some(spot) = teeth::parse(&study.description) else { continue };
                if let Ok(image) = self.ws.load_image(&study) {
                    images.insert(spot, teeth::slot_texture(ctx, study.pk, &image));
                }
            }
        }
        self.teeth.images = Some(images);
    }

    /// Study source "Import": a file takes the place of the exposure.
    fn import_for_tooth(&mut self) {
        let Some(patient) = self.acquisition_patient.clone() else { return };
        let Some(path) = (self.hooks.pick_image)() else { return };
        let imported = self.ws.import_image(&patient, &path);
        let Some(mut study) = self.check(imported) else { return };
        self.teeth.images = None;
        if let Some(spot) = self.teeth.next() {
            let named = self.ws.name_tooth(&mut study, &teeth::label(spot));
            if self.check(named).is_some() {
                self.teeth.mark_done(spot);
            }
        }
    }

    pub(super) fn acquisition_screen(&mut self, ui: &mut Ui) {
        self.teeth.follow(self.acquisition_patient.as_ref().map(|p| p.pk));
        self.capture_events();
        self.load_slots(ui.ctx());
        if self.capture.running() {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        } else {
            self.capture.auto_connect();
            // Wake twice a second so the background search result and the
            // next search happen without mouse movement (this screen only).
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        egui::Panel::left("acq-left")
            .exact_size(self.left_width.max(230.0))
            .resizable(false)
            .frame(egui::Frame::new().inner_margin(egui::Margin::same(8)))
            .show(ui, |ui| {
                theme::panel_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(ui.available_height());
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.acquisition_options(ui));
                });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin::same(8)))
            .show(ui, |ui| {
                theme::panel_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(ui.available_height());
                    let name = self.context_patient().map(|p| format!("{}  {} {}", p.id, p.details.first_name, p.details.last_name)).unwrap_or_default();
                    section(ui, t("ACQUISITION"));
                    ui.label(egui::RichText::new(name).size(18.0));
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        ui.add_space(8.0);
                        self.teeth.show(ui);
                        ui.add_space(10.0);
                        self.capture_bar(ui);
                        self.dose_line(ui);
                        ui.add_space(12.0);
                        self.sensor_panel(ui);
                    });
                });
            });
    }

    /// Left side: study source, tooth layout, single or continuous shooting
    /// and the X-ray trigger setting.
    fn acquisition_options(&mut self, ui: &mut Ui) {
        section(ui, t("NEW STUDY"));
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.capture.from_file, false, t("IO Sensor"));
            ui.selectable_value(&mut self.capture.from_file, true, t("Import"));
        });
        ui.add_space(10.0);
        section(ui, t("TEETH LAYOUT"));
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.teeth.child, false, t("Adult"));
            ui.selectable_value(&mut self.teeth.child, true, t("Child"));
        });
        if ui.add_enabled(self.teeth.any_selected(), egui::Button::new(t("Clear Selection"))).clicked() {
            self.teeth.clear();
            self.capture.armed = false;
        }
        ui.add_space(10.0);
        section(ui, t("ACQUISITION PREFERENCE"));
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.capture.continuous, false, t("Single"));
            ui.selectable_value(&mut self.capture.continuous, true, t("Continuous"));
        });
        ui.add_space(10.0);
        section(ui, t("IMAGE PREFERENCE"));
        let before = self.capture.preference;
        for (value, name) in [
            (Some(Preference::Endodontic), "Endodontic"),
            (Some(Preference::Periodontic), "Periodontic"),
            (Some(Preference::Restorative), "Restorative"),
            (None, "No filter"),
        ] {
            ui.radio_value(&mut self.capture.preference, value, t(name));
        }
        // A newly picked preference starts at the middle level, as in NanoPix.
        if before != self.capture.preference {
            self.capture.smart_contrast = postprocess::DEFAULT_LEVEL;
        }
        ui.add_enabled_ui(self.capture.preference.is_some(), |ui| {
            let caption = ui.label(t("Smart Contrast"));
            ui.add(egui::Slider::new(&mut self.capture.smart_contrast, 1..=5)).labelled_by(caption.id);
        });
        ui.add_space(10.0);
        egui::CollapsingHeader::new(t("X-RAY TRIGGER SETTING")).show(ui, |ui| self.generator(ui));
        let aed = lumodent::finnoray::Aed::from_preferences(!self.settings.generator_ac, self.settings.kv as u8, self.settings.ma as u8);
        self.capture.aed = Some(aed);
    }

    fn generator(&mut self, ui: &mut Ui) {
        let mut changed = false;
        ui.label(t("Generator Type"));
        ui.horizontal(|ui| {
            let mut ac = self.settings.generator_ac;
            ui.radio_value(&mut ac, false, "DC");
            ui.radio_value(&mut ac, true, "AC");
            if ac != self.settings.generator_ac {
                self.settings.set_generator_ac(ac);
                changed = true;
            }
        });
        ui.add_space(8.0);
        ui.label(t("Generator kV"));
        changed |= choice_grid(ui, "kv", &mut self.settings.kv, &KV);
        ui.add_space(8.0);
        ui.label(t("Generator mA"));
        let choices: &[&str] = if self.settings.generator_ac { &MA_AC } else { &MA_DC };
        changed |= choice_grid(ui, "ma", &mut self.settings.ma, choices);
        let aed = lumodent::finnoray::Aed::from_preferences(!self.settings.generator_ac, self.settings.kv as u8, self.settings.ma as u8);
        ui.label(egui::RichText::new(format!("{}: {} µGy", t("Exposure trigger"), aed.dose_ugy())).color(theme::muted()));
        if changed {
            let saved = self.settings.save(&self.ws.data.join("settings.txt"));
            self.check(saved);
            // A NanoPix 1 / 1.5 / 2 gets the new AED settings on its next
            // connect, which follows on its own.
            if self.capture.ftdi_session {
                self.capture.disconnect();
            }
        }
    }

    /// NanoPix's rating of the last shot, in its colours.
    fn dose_line(&self, ui: &mut Ui) {
        let Some((tooth, average)) = self.capture.dose else { return };
        let dose = Dose::of(average);
        let colour = match dose {
            Dose::Under => egui::Color32::from_rgb(0xe0, 0xb4, 0x00),
            Dose::Optimal => egui::Color32::from_rgb(0x4c, 0xc3, 0x6b),
            Dose::Over => egui::Color32::from_rgb(0xf0, 0x80, 0x20),
            Dose::ExtremelyOver => egui::Color32::from_rgb(0xe5, 0x48, 0x4d),
        };
        ui.horizontal(|ui| {
            if let Some(tooth) = tooth {
                ui.label(format!("{}:", teeth::label(tooth)));
            }
            ui.label(egui::RichText::new(t(dose.label())).color(colour).strong());
            ui.label(egui::RichText::new(format!("{}: {average}", t("Average value"))).color(theme::muted()));
        });
    }

    /// The scan button under the layout, and what the sensor is doing.
    fn capture_bar(&mut self, ui: &mut Ui) {
        let green = egui::Color32::from_rgb(0x4c, 0xc3, 0x6b);
        let connected = self.capture.connected.is_some();
        ui.horizontal(|ui| {
            let size = vec2(200.0, 44.0);
            if self.capture.from_file {
                if ui.add_sized(size, egui::Button::new(t("Import Image"))).clicked() {
                    self.import_for_tooth();
                }
                return;
            }
            if self.capture.armed {
                if ui.add_sized(size, egui::Button::new(t("Stop"))).clicked() {
                    self.capture.armed = false;
                }
                ui.label(egui::RichText::new(t("Waiting for exposure...")).size(20.0).color(theme::accent()).strong());
            } else {
                let button = egui::Button::new(egui::RichText::new(t("Capture")).size(20.0).strong()).fill(ui.visuals().selection.bg_fill);
                let ready = connected && self.teeth.next().is_some();
                if ui.add_enabled_ui(ready, |ui| ui.add_sized(size, button)).inner.clicked() {
                    self.capture.armed = true;
                }
                if !connected {
                    ui.label(egui::RichText::new(t("Sensor not connected")).color(theme::muted()));
                } else if self.teeth.next().is_none() {
                    ui.label(egui::RichText::new(t("Pick a tooth first.")).color(theme::muted()));
                } else {
                    ui.label(egui::RichText::new(t("Ready")).color(green).strong());
                }
            }
        });
    }

    fn sensor_panel(&mut self, ui: &mut Ui) {
        section(ui, t("SENSOR"));
        if let Some(connected) = self.capture.connected.clone() {
            let green = egui::Color32::from_rgb(0x4c, 0xc3, 0x6b);
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(vec2(12.0, 12.0), egui::Sense::hover());
                ui.painter().circle_filled(dot.center(), 5.0, green);
                ui.label(egui::RichText::new(t("Sensor detected")).color(green).strong());
                ui.label(egui::RichText::new(connected).strong());
            });
            ui.label(egui::RichText::new(&self.capture.status).color(theme::accent()));
            ui.horizontal(|ui| {
                if let Some(exposure) = self.capture.exposure.clone() {
                    let busy = exposure.load(Ordering::SeqCst);
                    if ui.add_enabled(!busy, egui::Button::new(t("Simulate Exposure")).min_size(vec2(160.0, 28.0))).clicked() {
                        exposure.store(true, Ordering::SeqCst);
                    }
                }
                if ui.add_sized([120.0, 28.0], egui::Button::new(t("Disconnect"))).clicked() {
                    self.capture.disconnect();
                }
            });
            if self.capture.captured > 0 {
                ui.label(format!("{}: {}", t("Images captured"), self.capture.captured));
            }
            if let Some(d) = self.capture.details.clone() {
                egui::Grid::new("sensor-details").num_columns(2).spacing(vec2(16.0, 4.0)).show(ui, |ui| {
                    let mut row = |k: &'static str, v: String| {
                        ui.label(egui::RichText::new(t(k)).color(theme::muted()));
                        ui.label(v);
                        ui.end_row();
                    };
                    row("Device type", d.model.clone());
                    row("Serial number", d.serial.clone());
                    row("Firmware", d.firmware.iter().filter(|f| !f.is_empty()).cloned().collect::<Vec<_>>().join(" / "));
                    row("USB ID", d.usb.map(|(v, p)| format!("{v:04X}:{p:04X}")).unwrap_or_else(|| "-".into()));
                    row("Resolution", format!("{} × {}", d.width, d.height));
                    row("Bit depth", if d.bits == 0 { "-".into() } else { format!("{} bit", d.bits) });
                    row("HDR", if d.hdr_mode != 0 { t("On").into() } else { t("Off").into() });
                });
                if d.usb.is_some() {
                    if self.capture.calibration.is_some() {
                        ui.label(t("Calibration files loaded"));
                    } else {
                        ui.label(egui::RichText::new(t("Calibration not found: images are not corrected.")).color(ui.visuals().warn_fg_color));
                        if ui.button(t("Choose Calibration Folder")).clicked() {
                            self.pick_calibration();
                        }
                    }
                }
            }
            return;
        }
        if self.capture.running() {
            ui.label(&self.capture.status);
            return;
        }
        if self.capture.devices.is_empty() {
            ui.label(t("Searching for a sensor. It connects by itself once plugged in."));
        }
        if ui.add_sized([160.0, 28.0], egui::Button::new(t("Use Simulator"))).clicked() {
            self.capture.start(Source::Simulator);
        }
        if !self.capture.status.is_empty() {
            ui.label(&self.capture.status);
        }
    }
}

/// Toggle buttons for one choice out of a list, wrapped onto rows.
fn choice_grid(ui: &mut Ui, id: &str, index: &mut usize, items: &[&str]) -> bool {
    let mut changed = false;
    ui.push_id(id, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (i, item) in items.iter().enumerate() {
                let on = *index == i;
                if ui.add_sized(vec2(64.0, 30.0), egui::Button::new(*item).selected(on)).clicked() && !on {
                    *index = i;
                    changed = true;
                }
            }
        });
    });
    changed
}
