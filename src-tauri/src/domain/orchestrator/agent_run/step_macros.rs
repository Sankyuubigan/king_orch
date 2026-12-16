//! Макросы шагов цикла `run_agent_node` (`agent_run/loop.rs`): перевод
//! `DispatchCtl` шага в управление циклом (Continue → следующая итерация,
//! Break → выход из цикла, Return → немедленный возврат из прогона).
//!
//! Вынесены из `loop.rs` (декомпозиция 17.12.2026), поведение не менялось.

/// Шаг, возвращающий `Result<DispatchCtl, String>`: ошибка шага — честный `Err` прогона.
macro_rules! step {
    ($e:expr) => {
        match $e? {
            DispatchCtl::Continue => continue,
            DispatchCtl::Break => break,
            DispatchCtl::Return(v) => return Ok(v),
        }
    };
}

/// Шаг, который может не сработать (`Option<DispatchCtl>`): `None` — идём дальше.
macro_rules! step_opt {
    ($e:expr) => {
        match $e {
            Some(DispatchCtl::Continue) => continue,
            Some(DispatchCtl::Break) => break,
            Some(DispatchCtl::Return(v)) => return Ok(v),
            None => {}
        }
    };
}

/// То же для шагов, возвращающих `Result<Option<DispatchCtl>, String>`:
/// ошибка шага — честный `Err` прогона, `None` — идём дальше.
macro_rules! step_res_opt {
    ($e:expr) => {
        match $e? {
            Some(DispatchCtl::Continue) => continue,
            Some(DispatchCtl::Break) => break,
            Some(DispatchCtl::Return(v)) => return Ok(v),
            None => {}
        }
    };
}

pub(crate) use {step, step_opt, step_res_opt};
