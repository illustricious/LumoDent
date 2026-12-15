#![windows_subsystem = "windows"]

mod ui;

use eframe::egui;
use lumodent::workspace::Workspace;
use lumodent::APP_NAME;
use std::path::PathBuf;

/// Where patient data lives. `LUMODENT_DATA` overrides it (portable installs, tests).
fn data_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("LUMODENT_DATA") {
        return Ok(PathBuf::from(dir));
    }
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    #[cfg(windows)]
    {
        let root = var("LOCALAPPDATA").ok_or("LOCALAPPDATA is unavailable")?;
        let folder = root.join(APP_NAME);
        // Builds before the rename stored data here; move it once.
        let legacy = root.join("NanoPix-Rust");
        if legacy.is_dir() && !folder.exists() {
            std::fs::rename(&legacy, &folder).map_err(|e| e.to_string())?;
        }
        Ok(folder)
    }
    #[cfg(target_os = "macos")]
    {
        Ok(var("HOME").ok_or("HOME is unavailable")?.join("Library/Application Support").join(APP_NAME))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = var("XDG_DATA_HOME")
            .filter(|p| p.is_absolute())
            .or_else(|| var("HOME").map(|h| h.join(".local/share")))
            .ok_or("HOME is unavailable")?;
        Ok(base.join("lumodent"))
    }
}

/// Opens the data folder. When LumoDent is first installed on a PC that has
/// the original NanoPix, NanoPix's databases are used from then on (unless
/// `LUMODENT_DATA` is set), and its preferences and clinic details are copied
/// into LumoDent's files. A PC where LumoDent already has its own database
/// keeps using it.
fn open_workspace(data: PathBuf) -> Result<Workspace, String> {
    let marker = data.join("nanopix-data.txt");
    // A folder chosen in Settings (or found before) wins over the INI.
    let remembered = std::fs::read_to_string(&marker).ok().map(|s| PathBuf::from(s.trim()));
    if let Some(install) = remembered.as_deref().and_then(lumodent::nanopix::Install::from_folder) {
        return Workspace::open_nanopix(data, &install);
    }
    let own_db = data.join("patients.sqlite3").exists() && !marker.exists();
    let install = (std::env::var_os("LUMODENT_DATA").is_none() && !own_db)
        .then(lumodent::nanopix::ini_path)
        .flatten()
        .and_then(|ini| lumodent::nanopix::detect(&ini));
    let Some(install) = install else { return Workspace::open(data) };
    let ws = Workspace::open_nanopix(data, &install)?;
    std::fs::write(&marker, install.data.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let settings = ws.data.join("settings.txt");
    if !settings.exists() {
        lumodent::nanopix::import_settings(&install).save(&settings)?;
        if ws.load_clinic().name.is_empty() {
            ws.save_clinic(&lumodent::nanopix::import_clinic(&install))?;
        }
    }
    Ok(ws)
}

/// Startup log: LumoDent is a GUI program (no console), so without this a
/// failure before the window opens leaves no trace at all. Written next to
/// the data folder as `lumodent.log` (overwritten on each start).
fn log_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join(APP_NAME).join("lumodent.log"))
    }
    #[cfg(not(windows))]
    {
        Some(std::env::temp_dir().join("lumodent.log"))
    }
}

fn log(msg: &str) {
    use std::io::Write;
    let Some(path) = log_path() else { return };
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(&path));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {msg}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"));
    }
}

/// Holds the adapter being tried until the window exists.
fn trial_path() -> Option<PathBuf> {
    log_path().map(|p| p.with_file_name("gpu-trial.txt"))
}

/// Shows a fatal error where the user can see it.
fn fatal(msg: &str) {
    log(&format!("FATAL: {msg}"));
    #[cfg(windows)]
    {
        #[link(name = "user32", kind = "raw-dylib")]
        extern "system" {
            fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
        }
        let hint = log_path().map(|p| format!("\n\nLog: {}", p.display())).unwrap_or_default();
        let text: Vec<u16> = format!("{msg}{hint}").encode_utf16().chain(Some(0)).collect();
        let caption: Vec<u16> = format!("{APP_NAME} could not start").encode_utf16().chain(Some(0)).collect();
        // MB_ICONERROR
        unsafe { MessageBoxW(0, text.as_ptr(), caption.as_ptr(), 0x10) };
    }
    #[cfg(not(windows))]
    eprintln!("{msg}");
}

/// Picks a GPU that can draw to the window, else any adapter left (on
/// Windows that includes Microsoft's software renderer, WARP), so a PC
/// with an old or missing graphics driver still opens.
fn pick_adapter(adapters: &[eframe::wgpu::Adapter], surface: Option<&eframe::wgpu::Surface<'_>>) -> Result<eframe::wgpu::Adapter, String> {
    use eframe::wgpu::DeviceType;
    for a in adapters {
        let i = a.get_info();
        log(&format!("adapter: {} ({:?}, {:?}, driver {})", i.name, i.backend, i.device_type, i.driver_info));
    }
    let key = |a: &eframe::wgpu::Adapter| {
        let i = a.get_info();
        format!("{:?} {}", i.backend, i.name)
    };
    // An adapter the previous start chose but never got a window from
    // crashed the process (a driver fault); skip it while others exist.
    let crashed = trial_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|s| s.trim().to_string());
    if let Some(c) = &crashed {
        log(&format!("previous start crashed with adapter: {c}"));
    }
    let usable = |a: &&eframe::wgpu::Adapter| surface.is_none_or(|s| a.is_surface_supported(s));
    let rank = |a: &&eframe::wgpu::Adapter| {
        let i = a.get_info();
        let kind = match i.device_type {
            DeviceType::DiscreteGpu => 0,
            DeviceType::IntegratedGpu => 1,
            DeviceType::VirtualGpu | DeviceType::Other => 2,
            DeviceType::Cpu => 3,
        };
        (crashed.as_deref() == Some(key(a).as_str()), kind, i.backend != eframe::wgpu::Backend::Dx12)
    };
    let chosen = adapters.iter().filter(usable).min_by_key(rank).or_else(|| adapters.first()).cloned();
    match chosen {
        Some(a) => {
            log(&format!("using adapter: {}", a.get_info().name));
            if let Some(p) = trial_path() {
                let _ = std::fs::write(p, key(&a));
            }
            Ok(a)
        }
        None => Err("No graphics adapter found (Direct3D 12 / Vulkan). Update the graphics driver.".into()),
    }
}

/// The window icon: the tooth mark on its dark disc (src/logo.rs).
fn window_icon() -> egui::IconData {
    use lumodent::logo;
    const N: usize = 64;
    egui::IconData { rgba: logo::render(N, true, logo::TOP, logo::BOTTOM), width: N as u32, height: N as u32 }
}

fn main() {
    if let Some(p) = log_path() {
        let _ = std::fs::remove_file(p);
    }
    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        log(&format!("panic: {info}\n{bt}"));
        fatal(&format!("LumoDent crashed: {info}"));
    }));
    log(&format!("{APP_NAME} {} starting ({} {})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH));
    if let Err(e) = run() {
        fatal(&format!("{e}"));
        std::process::exit(1);
    }
    log("exited normally");
}

fn run() -> eframe::Result {
    let workspace = data_dir().and_then(|d| {
        log(&format!("data folder: {}", d.display()));
        open_workspace(d)
    });
    match &workspace {
        Ok(w) => log(&format!("workspace open; NanoPix data: {:?}", w.legacy)),
        Err(e) => log(&format!("workspace error: {e}")),
    }
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default().with_surface_config(eframe::egui_wgpu::SurfaceConfig {
        present_mode: eframe::wgpu::PresentMode::AutoNoVsync,
        desired_maximum_frame_latency: Some(1),
    });
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
        // Vulkan drivers on some Windows PCs crash inside the driver (seen:
        // Intel igvk64.dll next to an AMD card), which no error handling
        // can catch. Direct3D 12 and OpenGL cover every Windows GPU, so
        // Vulkan is left out there unless WGPU_BACKEND asks for it.
        #[cfg(windows)]
        if std::env::var_os("WGPU_BACKEND").is_none() {
            setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12 | eframe::wgpu::Backends::GL;
        }
        setup.native_adapter_selector = Some(std::sync::Arc::new(pick_adapter));
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            // Matches the Linux desktop entry (packaging/linux/lumodent.desktop).
            .with_app_id("lumodent")
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([1024.0, 700.0])
            // LumoDent draws its own title bar with the menus (src/ui/mod.rs).
            .with_decorations(false)
            .with_resizable(true)
            .with_icon(window_icon()),
        // Without vsync waits: while Windows moves or resizes the window, the
        // app draws on the same thread as the move loop, and blocking in a
        // vsync present made dragging stutter on high-refresh screens. The UI
        // only redraws on input, so this does not spin the GPU when idle.
        wgpu_options,
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            log("window created");
            if let Some(p) = trial_path() {
                let _ = std::fs::remove_file(p);
            }
            let workspace = workspace.map_err(|e| format!("Cannot open the data folder: {e}"));
            let light = workspace.as_ref().is_ok_and(|w| ui::saved_light(&w.data));
            ui::theme::set_light(&cc.egui_ctx, light);
            ui::i18n::set_indonesian(workspace.as_ref().is_ok_and(|w| ui::saved_indonesian(&w.data)));
            let workspace = workspace?;
            Ok(Box::new(ui::App::new(workspace, ui::Hooks::native())))
        }),
    )
}
