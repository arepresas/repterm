#![warn(clippy::all, rust_2018_idioms)]

mod app;
mod blocks;
mod chat_view;
mod diagnostics;
mod events;
mod exec;
mod fonts;
mod gitinfo;
mod history;
mod links;
mod llm;
mod notifications;
mod persistence;
mod ports;
mod procs;
mod session;
mod settings;
mod shell;
mod tabs;
mod theme;
mod tools;
mod workflows;

fn main() -> eframe::Result {
    // Workflow import/export is headless and must run before any GUI setup.
    if let Some(code) = workflows::run_cli(std::env::args().skip(1)) {
        std::process::exit(code);
    }
    // Keep the perf workflow's headless smoke test (`repterm --help`) from
    // starting a window on CI runners that have no display. The release smoke
    // uses `repterm --version` to prove the binary matches Cargo.toml.
    if wants_help(std::env::args().skip(1)) {
        print_usage();
        return Ok(());
    }
    if wants_version(std::env::args().skip(1)) {
        print_version();
        return Ok(());
    }

    env_logger::init();

    // GUI launchers such as Nautilus provide no TERM. Shells need one to emit
    // OSC titles, which repterm uses to track the active directory.
    alacritty_terminal::tty::setup_env();

    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([900.0, 600.0])
            .with_min_inner_size([320.0, 240.0])
            .with_transparent(true),
        // Let Ctrl+C/V/X reach the PTY; repterm uses Ctrl+Shift for clipboard.
        clipboard_shortcuts: false,
        ..Default::default()
    };
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/repterm.png"))
        .map_err(|err| eframe::Error::AppCreation(Box::new(err)))?;
    options.viewport = options.viewport.with_icon(icon);
    // Release builds pick Vulkan first. On AMD Vega that corrupts text and
    // drops repaints. GL matches `WGPU_BACKEND=gl`, which renders correctly.
    #[cfg(target_os = "linux")]
    prefer_gl_unless_overridden(&mut options);

    eframe::run_native(
        "repterm",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)?))),
    )
}

/// `--help` and `-h` print usage. A value after `--workspace` is never a
/// flag, so `repterm --workspace --help` launches instead of printing help.
fn wants_help<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = arg.as_ref();
        if arg == "--" {
            break;
        }
        if arg == "--workspace" || arg.starts_with("--workspace=") {
            if arg == "--workspace" {
                let _ = args.next();
            }
            continue;
        }
        if arg == "--help" || arg == "-h" {
            return true;
        }
    }
    false
}

/// `--version` and `-V` print the package version. As with `--help`, a value
/// after `--workspace` is a workspace name, not a flag.
fn wants_version<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = arg.as_ref();
        if arg == "--" {
            break;
        }
        if arg == "--workspace" || arg.starts_with("--workspace=") {
            if arg == "--workspace" {
                let _ = args.next();
            }
            continue;
        }
        if arg == "--version" || arg == "-V" {
            return true;
        }
    }
    false
}

fn print_version() {
    println!("repterm {}", env!("CARGO_PKG_VERSION"));
}

fn print_usage() {
    println!(
        "repterm {}\n\nUsage: repterm [-h|--help] [-V|--version] [--workspace NAME]\n\
         \x20      repterm workflow <import|export> <file> [name]\n\n\
         A fast terminal emulator built with Rust, egui, and egui_term.\n\
         Set SHELL to choose the shell used by new tabs.",
        env!("CARGO_PKG_VERSION")
    );
}

/// Use GL on Linux unless `WGPU_BACKEND` already selects a backend.
#[cfg(target_os = "linux")]
fn prefer_gl_unless_overridden(options: &mut eframe::NativeOptions) {
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends =
            eframe::wgpu::Backends::from_env().unwrap_or(eframe::wgpu::Backends::GL);
    }
}

#[cfg(test)]
mod tests {
    use super::{wants_help, wants_version};

    #[test]
    fn help_flags_print_usage_but_workspace_values_do_not() {
        assert!(wants_help(["--help"]));
        assert!(wants_help(["-h"]));
        assert!(wants_help(["--workspace=name", "--help"]));
        assert!(!wants_help(["--workspace", "--help"]));
        assert!(!wants_help(["--workspace=name"]));
        assert!(!wants_help(["--workspace=--help"]));
    }

    #[test]
    fn version_flags_print_the_version_but_workspace_values_do_not() {
        assert!(wants_version(["--version"]));
        assert!(wants_version(["-V"]));
        assert!(wants_version(["--workspace=name", "--version"]));
        assert!(!wants_version(["--workspace", "--version"]));
        assert!(!wants_version(["--workspace=name"]));
        assert!(!wants_version(["--workspace=--version"]));
    }
}
