//! Корневой крейт King Orch (Фаза 0.3 Android-порта, PRP 261128_0153-6b5081f9).
//! Вся логика изолирована в слоях: api, domain, infra. Бинарь (main.rs) —
//! тонкий бутстраппер, вызывающий `run()`; на мобильных целях точку входа
//! подхватывает `tauri::mobile_entry_point` (поэтому она обязана жить в lib).

pub mod api;
pub mod domain;
pub mod infra;

use api::AppState;
use std::time::Instant;

/// Портативная раскладка для раннего init реестра путей (desktop-only, C5):
/// прежнее поведение — всё рядом с exe; отказ current_exe → корень '.'.
#[cfg(not(mobile))]
fn portable_layout_for_boot() -> platform_contract::DesktopPathLayout {
    platform_contract::desktop::portable_from_current_exe().unwrap_or_else(|e| {
        log::warn!("[paths] current_exe недоступен ({}), корень = '.'", e);
        platform_contract::DesktopPathLayout::portable(std::path::PathBuf::from("."))
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let process_started = Instant::now();
    // ── Логирование с первой миллисекунды запуска ──
    // Единый log::Log из plugin-log-collector (core rules §2.5): файл king_orch.log
    // РЯДОМ С EXE (юзер может прислать его, даже если приложение не открывается
    // или падает на старте), dev-зеркало test/last_logs.txt и вкладка «Логи».
    // Ранний pre-Tauri период пишется через early_* (краш-лог живёт сразу).
    // Desktop: exe-соседство легально — early-лог сразу. Android (C5): песочница
    // резолвится в setup (tauri-пути доступны только там) — лог стартует там же.
    #[cfg(not(mobile))]
    plugin_log_collector::early_init("king_orch.log");
    // Реестр раскладки путей (Фаза A2, PRP 261128_0153): единственный легальный
    // current_exe — внутри реестра (портативная раскладка = прежнее поведение).
    // Все сайты путей спрашивают infra::paths; Android (Фаза C5) подменит реализацию.
    // Desktop: портативная раскладка от current_exe (прежнее поведение).
    // Android (C5): реестр инитится в setup от AndroidPathLayout (песочница).
    #[cfg(not(mobile))]
    infra::paths::init(std::sync::Arc::new(
        portable_layout_for_boot(),
    ));
    // Пер-сессионный архив строк лога (PRP 261119): каждая log::-строка
    // ДОПОЛНИТЕЛЬНО дописывается в <exe>/session_logs/<session_id>.log и
    // переживает перезапуск приложения; живой king_orch.log по-прежнему
    // начинается чистым (core rules §2.5.1). Ранние early_log-строки идут
    // мимо хука — они и так в king_orch.log текущего запуска.
    #[cfg(not(mobile))]
    infra::init_session_logs();

    // Плагины llama-engine и cloud-routers владеют своими конфигами в
    // собственных каталогах (%APPDATA%/llama-engine, %APPDATA%/cloud-routers),
    // общих для всех хостов. Прежние вызовы set_app_data_dir_name("com.kingorch.app")
    // удалены: они давно no-op, а их комментарий («читает тот же app_config.json»)
    // описывал схему до переезда плагинов и маскировал рассинхрон списков моделей
    // (инцидент 25.10.26 — стык см. в доке infra::config).

    plugin_log_collector::early_log(
        "INFO",
        &format!("=== King Orch {}: запуск ===", env!("CARGO_PKG_VERSION")),
    );
    // Android (C5): строка ОБЯЗАНА быть под cfg — `paths::exe_dir()` при первом
    // обращении фиксирует в OnceLock ленивый desktop-фолбэк от `current_exe`
    // (на Android это `/system/bin`), после чего `init(AndroidPathLayout)` в
    // setup отвергается как «повторный» (first-wins). Доказанный регресс
    // 29.11.2026: `[paths] повторный init раскладки проигнорирован` →
    // bundled_data_dir() = None → агенты искались в `/system/bin/resources/…`
    // → «Загружено entry points: 0» → шапка «Агенты не выбраны», чат не запустить.
    #[cfg(not(mobile))]
    plugin_log_collector::early_log(
        "INFO",
        &format!("exe: {}", infra::paths::exe_dir().display()),
    );
    plugin_log_collector::early_log(
        "INFO",
        &format!(
            "OS: {} | arch: {} | CPU: {}",
            std::env::var("OS").unwrap_or_default(),
            std::env::consts::ARCH,
            std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default(),
        ),
    );
    plugin_log_collector::early_log(
        "INFO",
        &format!("[BOOT] early logging ready {}ms", process_started.elapsed().as_millis()),
    );

    // ── Выбор корней записи ──
    // Первым действием, ДО чтения конфига и ДО регистрации плагинов: и хост, и
    // плагины обязаны узнать одно и то же решение, а не разрешать путь каждый
    // сам и получать разные каталоги. Здесь же выбирается папка временных
    // файлов — системный %TEMP% может быть закрыт (песочница, антивирус,
    // политика), и тогда всё, что запускает дочерние процессы, ломается.
    #[cfg(not(mobile))]
    infra::storage::bootstrap();

    // ── Системный прокси: детект до любых HTTP-запросов ──
    #[cfg(not(mobile))]
    infra::system_proxy::detect_and_set_proxy();

    plugin_log_collector::early_log("INFO", "Tauri: создание приложения…");

    // ── WebView2: программный рендер UI (без GPU-процесса) ──
    // Окно в фоне под нагрузкой GPU (llama.cpp + другие программы) может
    // показывать белый/непрорисованный буфер из-за перезапуска GPU-процесса
    // WebView2. Перевод UI на софтварный композитинг (--disable-gpu) убирает
    // эту зависимость (сам llama.cpp живёт в отдельном процессе и грузит GPU).
    // ВАЖНО: переменная окружения WEBVIEW2_ADDITIONAL_BROWSER_ARGS WebView2
    // ИГНОРИРУЕТ, т.к. wry сам задаёт доп. аргументы (см. build.bat). Поэтому
    // флаг --disable-gpu пробрасывается через additionalBrowserArgs в
    // tauri.conf.json (и в dev-override, подключаемом через build.bat), а не через env.

    // ── Телеметрия: решение принимаем ДО создания Tauri-приложения ──
    // Настройка «Отправлять анонимные отчёты об ошибках» (по умолчанию
    // включена). Плагин логов регистрируется ВСЕГДА (вкладка «Логи» нужна в
    // любом случае), а облачная отправка управляется флагом set_reporting_enabled:
    // если юзер снял галочку — отправка в Aptabase физически блокируется.
    // Биндинг в скоупе run() — его захватывает setup-closure ниже (потребитель
    // `if !telemetry_enabled`). Вложенный cfg-блок дал бы E0425: замыкание не
    // видит переменные блочного скоупа (проверено: test.bat 08:03).
    #[cfg(not(mobile))]
    let telemetry_enabled: bool = infra::config::load_config_early().allow_error_reports;
    #[cfg(not(mobile))]
    plugin_log_collector::early_log(
        "INFO",
        if telemetry_enabled {
            "Телеметрия: включена (анонимные отчёты об ошибках)"
        } else {
            "Телеметрия: ОТКЛЮЧЕНА пользователем в настройках"
        },
    );

    #[cfg(not(mobile))]
    plugin_log_collector::early_log(
        "INFO",
        &format!("[BOOT] pre-Tauri checks done {}ms", process_started.elapsed().as_millis()),
    );

    let builder = tauri::Builder::default();
    let builder = builder.plugin(tauri_plugin_dialog::init());
    // shell/updater — desktop-only официально (мобильной поддержки нет, C3
    // PRP 261128_0153); on Android вместо них честное отсутствие команд.
    #[cfg(not(mobile))]
    let builder = builder.plugin(tauri_plugin_shell::init());
    #[cfg(not(mobile))]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    let builder = builder.plugin(tauri_plugin_process::init());
    // SAF-вложения (C6, PRP 261128_0153): материализация content:// URI из
    // системного пикера в cache_dir/imports/<session>/. Rust-API потребляет
    // api/file_utils.rs::materialize_and_describe (JS-биндинги не нужны).
    #[cfg(mobile)]
    let builder = builder.plugin(tauri_plugin_android_fs::init());
    // Foreground service (C7, PRP 261128_0153): сворачивание приложения не
    // убивает прогон. Старт/стоп — вокруг хода (setProcessingState).
    #[cfg(mobile)]
    let builder = builder.plugin(tauri_plugin_run_keeper::init());
    // Шлюз облачных LLM (SSOT) — НА ВСЕХ платформах (G1, PRP Android-gateway):
    // команды get_status/ensure_started/get_combos/chat_completion нужны фронту
    // и на Android, где шлюз работает in-process (axum в tokio-таске). Регистрация
    // обязательна раньше, чем фронт смонтирует <cloud-routers-panel>, иначе
    // каждые 15 с в лог летит «Plugin not found».
    let builder = builder.plugin(plugin_cloud_routers::init());
    // Каналы Hydra (SSOT plugin-proxy-channels): desktop — демон, Android —
    // in-process proxy-only (mihomo/JNI) или сессия ProxyHydra по signature-AIDL.
    let builder = builder.plugin(plugin_proxy_channels::init());
    let builder = builder.plugin(plugin_log_collector::init());
    // «О приложении» — НА ВСЕХ платформах (Android-откат, PRP 261221):
    // история релизов/проверка/установка живут в плагине, хост не держит второй
    // адаптер. Регистрируется ПОСЛЕ log-collector: `resolve_pending` на старте
    // пишет вердикт по прошлой установке в общий лог, и логгер уже должен быть.
    let builder = builder.plugin(plugin_about_updates::init());
    // ── Desktop-only плагины (C3): иконка окна tao, llama-server, sd.cpp,
    // trellis, ffmpeg-обёртка. На Android их нет (C4: LlmBackend::Unavailable).
    #[cfg(not(mobile))]
    let builder = builder
        // Обход пробела tauri/tao: taskbar ICON_BIG (таури выставляет только SMALL).
        // Хук on_window_ready срабатывает в момент создания окна — до .setup ниже,
        // где происходит show(), и до создания кнопки панели задач (доказательство
        // цепочки: tasks/261121_0129-968f4939/21.11.2026 Перенос иконки панели
        // задач в плагин.md).
        .plugin(plugin_tauri_window_icon::init())
        // Движок llama.cpp — переиспользуемый плагин (SSOT). Регистрирует
        // команды движка/моделей, owns процесс llama-server (kill на выходе).
        .plugin(plugin_llama_engine::init())
        // Движок изображений stable-diffusion.cpp (SSOT), 3D trellis, ffmpeg.
        .plugin(plugin_media_gen_engine::init())
        .plugin(plugin_mesh_engine::init())
        .plugin(plugin_ffmpeg_wrapper::init());
    // Единый движок скачивания (SSOT): engine, bin, app update, шлюз cloud-routers —
    // кросс-платформенный (reqwest-уровень 1), работает и на Android (C3).
    let builder = builder.plugin(plugin_downloader::init());

    let builder = builder.manage(AppState::new());
        let builder = builder.setup(move |app| {
            log::info!("[BOOT] setup begin {}ms", process_started.elapsed().as_millis());

            // ── Mobile (C5, PRP 261128_0153): песочница резолвится здесь —
            // tauri-пути доступны только с AppHandle. Порядок = desktop-порядок
            // run(): лог → раскладка → сессионный архив → storage → прокси →
            // телеметрия. Значение телеметрии возвращает блок (потребитель ниже
            // общий для обеих платформ). Ранние desktop-строки «exe: …» на
            // Android опущены: exe-детектор DevRepo/Installed в песочнице не
            // имеет смысла.
            #[cfg(mobile)]
            let telemetry_enabled: bool = {
                use tauri::Manager;
                let data = app.path().app_data_dir()?;
                let cache = app.path().app_cache_dir()?;
                let logs = data.join("logs");
                std::fs::create_dir_all(&logs)?;
                plugin_log_collector::set_log_dir(logs);
                plugin_log_collector::early_init("king_orch.log");
                infra::paths::init(std::sync::Arc::new(
                    platform_contract::AndroidPathLayout::new(data, cache),
                ));
                infra::init_session_logs();
                infra::storage::bootstrap();
                infra::system_proxy::detect_and_set_proxy();
                // M2: агенты и пресеты лежат в assets/ APK — материализуем их
                // в песочницу до первого вызова get_agents. Отказ — в лог.
                if let Err(e) = infra::mobile_assets::materialize(app.handle()) {
                    log::error!("[BOOT] материализация bundled-ресурсов из APK: {}", e);
                }
                infra::config::load_config_early().allow_error_reports
            };
            #[cfg(mobile)]
            log::info!(
                "Телеметрия: {}",
                if telemetry_enabled { "включена (анонимные отчёты об ошибках)" } else { "ОТКЛЮЧЕНА пользователем в настройках" }
            );

            // ── Окно: показ → страховка WebView2 ──
            // Окно создаётся скрытым (visible: false в tauri.conf.json и в
            // devWindow .build-config.json). Иконки панели задач (SMALL+BIG)
            // выставляет плагин plugin-tauri-window-icon в момент создания
            // окна — до этого .setup и до show() (обход пробела tauri/tao:
            // кнопка панели запрашивает WM_GETICON один раз при создании,
            // т.е. при показе окна; диагностика 06.11.26). Далее — страховка
            // белого экрана: события окна (фокус/закрытие) в лог и
            // принудительная перерисовка при возврате фокуса (глюк compositor
            // под нагрузкой GPU). Важно: on_window_event вешается на САМО окно
            // (WebviewWindow), а не на App; события Occluded в WebView2/Tauri
            // нет — только Focused, Destroyed и пр. (см. docs.rs tauri::WindowEvent).
            {
                use tauri::Manager;
                if let Some(win) = app.get_webview_window("main") {
                    // show/set_focus — desktop-only API WebviewWindow (C4): на
                    // мобильных окно создаётся и активируется платформой.
                    #[cfg(not(mobile))]
                    {
                        let _ = win.show();
                        let _ = win.set_focus();
                    }

                    // Отдельный клон для замыкания: сам `win` борруется методом
                    // on_window_event(&self), а клон перемещается в замыкание.
                    let cb_win = win.clone();
                    win.on_window_event(move |event| {
                        match event {
                            tauri::WindowEvent::Focused(focused) => {
                                let f = *focused;
                                if f {
                                    let _ = cb_win.eval("void document.documentElement.offsetHeight");
                                }
                            }
                            tauri::WindowEvent::Destroyed => {
                                log::info!("[WV] Destroyed");
                            }
                            _ => {}
                        }
                    });
                } else {
                    log::error!("[BOOT] окно main не найдено — окно не будет показано (окно объявлено в tauri.conf.json, None невозможен)");
                }
            }

            let app_handle = app.handle();

            // ── Версии exe и рантайма обязаны сходиться ──
            // Версионная раскладка ресурсов (`resources/<version>/`) держится на
            // env!("CARGO_PKG_VERSION") внутри exe, а папку создаёт установщик по
            // версии из tauri.conf.json. Расхождение = «агентов нет» у пользователя,
            // поэтому фиксируем его в логе громко, а не молча.
            {
                let exe_version = app.package_info().version.to_string();
                let build_version = env!("CARGO_PKG_VERSION");
                if exe_version != build_version {
                    log::error!(
                        "[BOOT] версия exe {} ≠ версия сборки {} — ресурсы ищутся в resources/{}",
                        exe_version,
                        build_version,
                        build_version
                    );
                }
            }

            // ── Ресурсы: режим запуска и уборка прошлых версий ──
            // В установленной копии ресурсы читаются строго из resources/<version>/;
            // папки прошлых версий и legacy-хвосты из корня $INSTDIR удаляются здесь,
            // до старта воркеров (иначе старый агент успевает попасть в резолв).
            // Ошибки удаления не фатальны — повторятся на следующем запуске.
            #[cfg(not(mobile))]
            match infra::runtime_layout() {
                infra::RuntimeLayout::DevRepo { repo_root } => {
                    log::info!("[resources] режим dev-репозитория: {}", repo_root.display());
                }
                infra::RuntimeLayout::Installed { exe_dir } => {
                    log::info!(
                        "[resources] установленная копия: {} (версия {})",
                        exe_dir.display(),
                        env!("CARGO_PKG_VERSION")
                    );
                    infra::cleanup_stale_bundled_resources();
                }
            }
            #[cfg(mobile)]
            log::info!(
                "[resources] Android-песочница: ресурсы — внутри APK (asset-канал), файловая раскладка ресурсов не применяется"
            );

            // Корни подтверждены штатным `app.path()`, данные разнесены из прежнего
            // каталога, недописанные записи проиграны из журнала.
            infra::storage::init(&app_handle);

            // Машинный корень установки роутеров: хранилище хоста сообщается
            // плагину cloud-routers и хранится в ЕГО общем конфиге (first-wins,
            // 19.11.2026) — дефолт установки шлюза ложится в KingOrchData, а не
            // в %APPDATA%. First-wins — не per-app конфиг: исторический кейс
            // `cloud_routers_dir` (см. infra/data_dir.rs) показал, что хостовый
            // путь разводит папку шлюза по приложениям. Ошибка не фатальна:
            // дефолт остаётся %APPDATA%, а установка всё равно честно упадёт,
            // если конфиг-каталог недоступен.
            #[cfg(not(mobile))]
            if let Err(e) = plugin_cloud_routers::set_default_install_root(
                &app_handle,
                &infra::data_dir::resolve(&app_handle),
            ) {
                log::warn!("[BOOT] cloud-routers install_root не записан: {e}");
            }

            // G6 (PRP Android-gateway): на мобильном платформа НЕ имеет ни
            // `%APPDATA%`, ни рядомстоящего exe — конфиг и данные шлюза обязаны
            // лежать строго внутри песочницы `app_data_dir()`.
            //
            // Сеттер здесь БОЛЬШЕ НЕ НУЖЕН: плагин резолвит песочницу сам из
            // `AppHandle` (`router::config::data_dir_for`) — порядок setup'ов
            // перестал влиять. Раньше хост задавал корень в своём setup, то есть
            // ПОЗЖЕ setup'а плагина, и автозапуск читал конфиг по desktop-фолбэку
            // → молча не срабатывал (инцидент 04.12.2026). Оставлен вызов ради
            // обратной совместимости API: он лишь фиксирует корень в глобальном
            // слоте, продуктовый путь от него не зависит.
            #[cfg(mobile)]
            {
                use tauri::Manager;
                if let Err(e) = plugin_cloud_routers::set_sandbox_root(
                    &app_handle.path().app_data_dir()
                        .map_err(|e| format!("app_data_dir недоступен: {}", e))?,
                ) {
                    log::error!("[BOOT] cloud-routers sandbox root не задан: {e}");
                }
                // TZ Android: ProxyHydra активна → сессия по signature-AIDL;
                // иначе собственная proxy-only сессия plugin-proxy-channels.
                // Сессия применяется к слоту hydra-combo в gateway.json перед
                // стартом embedded-шлюза (prepare_local_proxy).
                let proxy_app = app_handle.clone();
                let installed = plugin_cloud_routers::mobile::set_local_proxy_resolver(move || {
                    let s = plugin_proxy_channels::mobile_gateway_session(&proxy_app)
                        .map_err(|e| format!("локальный прокси-канал недоступен: {e}"))?;
                    Ok(plugin_cloud_routers::mobile::LocalProxySession {
                        port: s.port,
                        user: s.user,
                        password: s.password,
                        channel: s.active_channel,
                        source: s.source,
                    })
                });
                if !installed {
                    log::warn!("[BOOT] cloud-routers: резолвер локального прокси уже был установлен");
                }
            }


            // Материализация дефолтов путей бандлов медиа-движков (PRP 26.11.20,
            // Шаг 3): ключи image_bundle_dir/video_bundle_dir при отсутствии в
            // конфиге вычислялись при КАЖДОМ чтении (data_dir → диск с макс.
            // свободным местом → exe-фолбэк) — вставка диска/смена хранилища
            // тихо «уводила» путь, скачанные веса «пропадали» и перекачивались.
            // Отсутствующее состояние = записанный путь: одна идемпотентная
            // запись при старте, sdcpp_dir сознательно не трогается (дефолт
            // плагина — <exe>/sdcpp, другой паттерн).
            infra::data_dir::materialize_media_defaults(&app_handle);

            // ── Санитария хвостов sidecar-локов (SQLite hot-journal-паттерн) ──
            // Лок интересен только на время операции записи; после успеха он
            // удаляется сам (`CrossLock::drop`), но хвост от обрыва процесса
            // возможен — его подбирает свип при старте. Занятость определяется
            // захватом fs2-блокировки, а не наличием файла: живой лок
            // соседнего процесса свип не тронет. Здесь, а не до Tauri: до init
            // плагина логов `log::info!` выбрасывался, строка свипа в лог не
            // попадала (кейс первого прогона 18.10.26).
            {
                let data_root = infra::storage::app_data_root();
                for dir in [data_root.clone(), data_root.join("sessions")] {
                    if let Err(e) = json_store::sweep_stale_locks(&dir) {
                        // Не фатально: хвосты безвредны, повторим на следующем старте.
                        log::warn!("санитария хвостов {} не прошла: {}", dir.display(), e);
                    }
                }
            }

            // GPU-детекция для выбора варианта llama.cpp — desktop-only (C3):
            // на Android NVML и llama-инсталлер отсутствуют структурно.
            #[cfg(not(mobile))]
            std::thread::spawn(|| {
                let detection_started = Instant::now();
                let gpu = infra::gpu_detector::detect_gpu();
                let required_variant = match infra::gpu_detector::required_cuda_gen(&gpu) {
                    Some(infra::gpu_detector::CudaGen::Cuda13) => infra::llamacpp_installer::VARIANT_CUDA13,
                    Some(infra::gpu_detector::CudaGen::Cuda12) => infra::llamacpp_installer::VARIANT_CUDA,
                    None => infra::llamacpp_installer::VARIANT_CPU,
                };
                log::info!(
                    "GPU: {} | CUDA драйвер: {}.{} | compute: {}.{} | нужен вариант: {} | detection {}ms",
                    if gpu.gpu_name.is_empty() { "не обнаружена" } else { &gpu.gpu_name },
                    gpu.cuda_major,
                    gpu.cuda_minor,
                    gpu.compute_major,
                    gpu.compute_minor,
                    required_variant,
                    detection_started.elapsed().as_millis(),
                );
            });

            // 🔐 Форвардинг запросов разрешений в UI (плашка с 3 кнопками).
            api::permissions::init_permission_forwarding(&app_handle);

            // Облачная отправка: блокируем, если юзер снял галочку. Плагин логов
            // поднял своё reporting-состояние из tauri.conf.json при регистрации.
            if !telemetry_enabled {
                plugin_log_collector::set_reporting_enabled(false);
            }
            plugin_log_collector::track_event("app_started", None);
            std::thread::spawn(|| {
                infra::network_diagnostics::run_diagnostics();
            });

            let sessions_path = infra::session_manager::sessions_dir(&app_handle);
            log::info!("setup(): каталог сессий — {}", sessions_path.display());

            // ── Новая архитектура: движок llama.cpp — ОТДЕЛЬНЫЙ процесс ──
            // Приложение НЕ линкует llama.cpp нативно (нет PE-импортов и DLL
            // рядом с exe). Инференс идёт через llama-server.exe по HTTP,
            // поэтому на старте нужен только сам движок в папке <exe>/llamacpp.
            // Папка движка <exe>/llamacpp — desktop-only (C3): на Android
            // llama-движка нет (C4 Unavailable), проверка установки не смыслена.
            #[cfg(not(mobile))]
            {
                let engine_dir = infra::get_engine_dir(&app_handle);
                if infra::llamacpp_installer::has_any_installed(&engine_dir) {
                    log::info!("setup(): движок llama.cpp найден");
                } else {
                    log::info!("setup(): движок llama.cpp НЕ установлен (инференс будет недоступен до установки)");
                }
            }

            // Реестр возможностей (PRP B1): снимок Available/Unavailable при
            // старте — до UI, чтобы B4 показывал причины без запуска графов.
            infra::capabilities::init(&app_handle);
            // Проверка обновления движка llama — desktop-only (C3): плагин
            // движка на Android не существует.
            #[cfg(not(mobile))]
            {
                let app_for_update = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = plugin_llama_engine::commands::check_engine_update(app_for_update).await;
                });
            }

            log::info!("[BOOT] setup complete {}ms", process_started.elapsed().as_millis());

            Ok(())
        });
    // Реестр команд. api::updater — desktop-only (C3, PRP 261128_0153):
    // установка exe-инсталлера на Android не существует структурно.
    // Два списка ниже держать СИНХРОННО (mobile = без api::updater).
    #[cfg(not(mobile))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        api::capabilities::get_capabilities,
        api::capabilities::get_platform,
            api::config::get_config,
            api::config::set_config_value,
            api::config::get_data_dir,
            api::config::set_data_dir,
            api::config::reset_max_gen_tokens,
            api::config::set_last_model,
            api::config::set_theme,
            api::config::set_tabs,
            api::agents::get_agents,
            api::sessions::get_sessions,
            api::sessions::load_session,
            api::sessions::save_session,
            api::sessions::delete_session,
            api::sessions::rename_session,
            api::sessions::open_session_folder,
            api::chat::chat_request,
            api::chat::stop_processing,
            api::permissions::respond_permission,
            api::tokenizer::count_tokens,
            api::chat::get_prompt_preview,
            api::graph::read_workflow_file,
            api::graph::save_workflow,
            api::test::run_iterative_test,
            api::test::read_test_file,
            api::test::write_test_results,
            api::test::get_pipeline_test_list,
            api::test::run_pipeline_test_cmd,
            api::test::write_pipeline_batch_report,
            api::test::run_custom_prompt_test,
            api::test::write_custom_prompt_report,
            api::test::list_test_reports,
            api::test::read_test_report,
            api::test::cancel_test_run,
            api::test::run_triage_test_cmd,
            api::test::write_triage_report,
            api::coding_test::get_coding_bench_info,
            api::coding_test::run_coding_bench,
            api::file_utils::write_text_file,
            api::file_utils::read_text_file,
            api::file_utils::get_attachment_metadata,
            api::file_utils::get_image_data_url,
            api::file_utils::get_video_data_url,
            api::file_utils::save_image_from_path,
            api::file_utils::reveal_path,
            api::file_utils::save_image_file,
        api::translate::translate_message,
        // T1: перенос настроек ПК↔Android (QR + файловый фоллбэк).
        api::profile_transfer::export_profile_qr,
        api::profile_transfer::cancel_profile_export,
        api::profile_transfer::import_profile_from_qr,
        api::profile_transfer::export_profile_file,
        api::profile_transfer::import_profile_file,
        api::profile_transfer::export_profile_to_path,
        api::profile_transfer::import_profile_from_path,
        api::updater::check_github_release_update,
        api::updater::install_update_from_github,
        // Команды движка/моделей/параметров регистрирует плагин
        // plugin-llama-engine (get_engine_status, install_llamacpp,
        // add_model, get_model_params, download_model и т.д.).
    ]);
    // Mobile-список = desktop-список БЕЗ api::updater (держать синхронно).
    #[cfg(mobile)]
    let builder = builder.invoke_handler(tauri::generate_handler![
        api::capabilities::get_capabilities,
        api::capabilities::get_platform,
        api::config::get_config,
        api::config::set_config_value,
        api::config::get_data_dir,
        api::config::set_data_dir,
        api::config::reset_max_gen_tokens,
        api::config::set_last_model,
        api::config::set_theme,
        api::config::set_tabs,
        api::agents::get_agents,
        api::sessions::get_sessions,
        api::sessions::load_session,
        api::sessions::save_session,
        api::sessions::delete_session,
        api::sessions::rename_session,
        api::sessions::open_session_folder,
        api::chat::chat_request,
        api::chat::stop_processing,
        api::permissions::respond_permission,
        api::tokenizer::count_tokens,
        api::chat::get_prompt_preview,
        api::graph::read_workflow_file,
        api::graph::save_workflow,
        api::test::run_iterative_test,
        api::test::read_test_file,
        api::test::write_test_results,
        api::test::get_pipeline_test_list,
        api::test::run_pipeline_test_cmd,
        api::test::write_pipeline_batch_report,
        api::test::run_custom_prompt_test,
        api::test::write_custom_prompt_report,
        api::test::list_test_reports,
        api::test::read_test_report,
        api::test::cancel_test_run,
        api::test::run_triage_test_cmd,
        api::test::write_triage_report,
        api::coding_test::get_coding_bench_info,
        api::coding_test::run_coding_bench,
        api::file_utils::write_text_file,
        api::file_utils::read_text_file,
        api::file_utils::get_attachment_metadata,
        api::file_utils::get_image_data_url,
        api::file_utils::get_video_data_url,
        api::file_utils::save_image_from_path,
        api::file_utils::reveal_path,
        api::file_utils::save_image_file,
        api::translate::translate_message,
        // T1: перенос настроек ПК↔Android (QR + файловый фоллбэк).
        api::profile_transfer::export_profile_qr,
        api::profile_transfer::cancel_profile_export,
        api::profile_transfer::import_profile_from_qr,
        api::profile_transfer::export_profile_file,
        api::profile_transfer::import_profile_file,
        api::profile_transfer::export_profile_to_path,
        api::profile_transfer::import_profile_from_path,
    ]);
    builder
        .build(tauri::generate_context!())
        .expect("ошибка создания приложения Tauri")
        .run(|_app_handle, _event| {
            // Гарантированное убийство движка llama.cpp (llama-server.exe) при
            // выходе обрабатывает плагин plugin-llama-engine (on_event
            // ExitRequested → kill_active_engines; дополнительно каждый движок
            // назначен в Windows Job Object с KILL_ON_JOB_CLOSE).
        });

    log::info!("Приложение закрыто");
}
