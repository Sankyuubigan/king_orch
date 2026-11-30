use serde::de::DeserializeOwned;
use tauri::{plugin::PluginApi, AppHandle, Runtime};

use crate::Result;

pub fn init<R: Runtime, C: DeserializeOwned>(
    _app: &AppHandle<R>,
    _api: PluginApi<R, C>,
) -> crate::Result<RunKeeper<R>> {
    Ok(RunKeeper(std::marker::PhantomData))
}

/// Десктоп: foreground-сервиса не существует — команды честный no-op
/// (§0.7: фейковых состояний нет; ход и так живёт, пока окно открыто).
pub struct RunKeeper<R: Runtime>(std::marker::PhantomData<R>);

impl<R: Runtime> RunKeeper<R> {
    pub fn start(&self) -> Result<()> {
        Ok(())
    }

    pub fn stop(&self) -> Result<()> {
        Ok(())
    }
}
