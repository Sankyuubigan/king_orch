use serde::de::DeserializeOwned;
use tauri::{
    plugin::{PluginApi, PluginHandle},
    AppHandle, Runtime,
};

use crate::Result;

#[cfg(target_os = "android")]
const PLUGIN_IDENTIFIER: &str = "com.kingorch.app.runkeeper";

// initializes the Kotlin plugin class
pub fn init<R: Runtime, C: DeserializeOwned>(
    _app: &AppHandle<R>,
    api: PluginApi<R, C>,
) -> crate::Result<RunKeeper<R>> {
    #[cfg(target_os = "android")]
    let handle = api
        .register_android_plugin(PLUGIN_IDENTIFIER, "RunKeeperPlugin")
        .map_err(|e| crate::Error(e.to_string()))?;
    #[cfg(target_os = "ios")]
    let handle = api.register_ios_plugin(init_plugin_run_keeper)?;
    Ok(RunKeeper(handle))
}

/// Доступ к API run-keeper (мобильный PluginHandle).
pub struct RunKeeper<R: Runtime>(PluginHandle<R>);

impl<R: Runtime> RunKeeper<R> {
    /// Старт foreground-сервиса. Kotlin: RunKeeperPlugin.start.
    pub fn start(&self) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("start", ())
            .map(|_| ())
            .map_err(|e| crate::Error(format!("{}", e)))
    }

    /// Стоп сервиса. Kotlin: RunKeeperPlugin.stop.
    pub fn stop(&self) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("stop", ())
            .map(|_| ())
            .map_err(|e| crate::Error(format!("{}", e)))
    }
}

// declared for iOS builds; PRP 261128_0153 — Android-only, iOS не собирается
#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_run_keeper);
