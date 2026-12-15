#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::time::Duration;

use typr_lib::app::{self, AppHandle};
use typr_lib::app_ops;
use typr_lib::local::{runtime::Paths as LocalPaths, LocalEngine};
use typr_lib::logger;
use typr_lib::settings::Settings;
use typr_lib::{ask, autostart, history, overlay, single_instance, sounds};

fn main() {
    // Started by Typr itself to run a local model (local/worker.rs)
    if std::env::args().nth(1).as_deref() == Some(typr_lib::local::worker::ARG) {
        std::process::exit(typr_lib::local::worker::run());
    }
    // The quick ask window on its own: a demo and its measurements
    #[cfg(target_os = "windows")]
    {
        use typr_lib::ask::native::demo;
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some(demo::DEMO_ARG) => return demo::run_demo(&args[1..]),
            Some(demo::BENCH_ARG) => return demo::run_bench(),
            Some(demo::CHILD_ARG) => return demo::run_child(),
            _ => {}
        }
    }

    logger::init();

    let _instance_guard = match single_instance::acquire(app_ops::on_second_instance) {
        single_instance::Acquire::Primary(guard) => guard,
        single_instance::Acquire::Secondary => return,
    };

    let config_dir = app_ops::config_dir();
    let settings = Settings::load(&config_dir);
    logger::set_enabled(settings.developer_mode);
    let startup_settings = settings.clone();
    let startup_dir = config_dir.clone();
    let autostarted = std::env::args().any(|arg| arg == autostart::ARG);
    let core = AppHandle::new(
        settings,
        config_dir,
        LocalEngine::new(LocalPaths::new(LocalPaths::default_root())),
    );
    app_ops::set_global_app(core.clone());
    app_ops::install_event_bridge(&core);
    logger::attach_app(core.clone());
    core.local_engine().attach(core.clone());

    // The latest dictations, kept between runs
    history::init(startup_dir.clone(), startup_settings.history_limit());
    history::watch_files(core.clone());
    // Parakeet TDT 0.6B v3 became Parakeet Ultra: an old download is
    // removed silently and the new model downloads in its place
    if core.local_engine().remove_retired_model() {
        if let Err(e) =
            core.local_engine()
                .download_model(typr_lib::local::catalog::DEFAULT_MODEL)
        {
            log::warn!("Parakeet Ultra didn't start downloading: {}", e);
        }
    }
    core.local_engine().restore_runtime();
    app_ops::log_environment(&startup_dir, &startup_settings);
    autostart::refresh();
    sounds::set_enabled(startup_settings.sounds);
    // A question typed into the quick ask window's field reads them when sent
    ask::read_settings_with(|core| core.settings());

    if let Err(e) = app_ops::start_tray(&core) {
        log::error!("Failed to start the tray icon: {}", e);
    }

    // Recording indicator (small mic, always on top, top right or bottom
    // centre). It waits behind the edge of the screen or the taskbar and
    // slides in only while dictating
    overlay::create(startup_settings.indicator_position);
    app_ops::sync_overlay(&core);

    if let Err(e) = app_ops::register_hotkeys(&core, &startup_settings) {
        log::error!("Failed to register the hotkeys at startup: {}", e);
    }

    // Started with Windows: straight to the tray, unless the first-run
    // setup still has to be done
    if autostarted && startup_settings.setup_done {
        log::info!("Started with Windows, waiting in the tray");
    } else {
        app_ops::show_main_window();
    }

    app_ops::start_update_checks(&core);

    // Debug builds: TYPR_ASK_PREVIEW="question" asks it about the
    // selection in front a few seconds after start (ask::preview)
    #[cfg(debug_assertions)]
    if let Some(question) = std::env::var("TYPR_ASK_PREVIEW")
        .ok()
        .filter(|q| !q.trim().is_empty())
    {
        app::spawn(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            let settings = core.settings();
            ask::preview(&core, &settings, &question).await;
        });
    }

    // The tray, hotkeys, recorder, quick ask window and main window each run
    // on their own threads; the process stays alive in the tray until Exit.
    loop {
        std::thread::park_timeout(Duration::from_secs(3600));
    }
}
