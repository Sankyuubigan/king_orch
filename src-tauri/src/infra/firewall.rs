//! Правило брандмауэра Windows для LAN-выдачи профиля (перенос ПК→Android).
//!
//! ## Зачем это состояние вообще нужно (§00.2)
//!
//! Выдача профиля поднимает временный HTTP-сервер на `0.0.0.0:<эфемерный порт>`
//! и кладёт адрес в QR. Телефон стучится снаружи — то есть соединение
//! **входящее**. Если для exe нет разрешающего правила, Windows молча режет
//! пакеты: QR рисуется, сервер жив, а импорт падает «ни один LAN IP из QR не
//! ответил». Причём у профиля `Public` по умолчанию `NotifyOnListen=False`,
//! поэтому стандартное окно «разрешить приложению доступ?» даже не появляется —
//! отказ полностью тихий.
//!
//! Доказано на машине владельца 05.12.2026: телефон → ПК = `nc: Timeout`,
//! после добавления inbound-правила тот же запрос = `HTTP/1.0 200 OK`.
//!
//! Поэтому QR не показывается, пока правила нет: мёртвый QR хуже честного
//! отказа. Правило ищется **по пути программы**, а не по имени правила —
//! иначе правило dev-копии (`D:\Programs\cargo-target\...`) выдавало бы ложное
//! «всё разрешено» установленной копии в другом каталоге.

use std::path::Path;

/// Что известно о входящем правиле для конкретного исполняемого файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleState {
    /// Разрешающее входящее правило уже есть — телефон достучится.
    Present,
    /// Правило добавлено этим вызовом.
    Added,
    /// Не Windows: правил брандмауэра Windows здесь нет, ограничений нет.
    NotApplicable,
}

/// Результат опроса правил (чистая классификация вывода PowerShell).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// Есть включённое входящее Allow-правило.
    Allow,
    /// Есть включённое входящее Block-правило — оно сильнее любого Allow.
    Block,
    /// Правил для этого exe нет (или они выключены).
    None,
}

/// Разобрать ответ скрипта-опроса. Вынесено отдельно, чтобы правило
/// классификации проверялось тестом без запуска PowerShell.
fn parse_probe(stdout: &str) -> Probe {
    // Скрипт печатает ровно один маркер. Ищем его, а не «первое слово»:
    // PowerShell может добавить предупреждение импорта модуля перед выводом.
    for line in stdout.lines() {
        match line.trim() {
            "ALLOW" => return Probe::Allow,
            "BLOCK" => return Probe::Block,
            "NONE" => return Probe::None,
            _ => {}
        }
    }
    Probe::None
}

/// Экранирование строки для PowerShell в одинарных кавычках: внутри литерала
/// `'...'` единственный спецсимвол — сама кавычка, она удваивается.
fn ps_quote(value: &str) -> String {
    value.replace('\'', "''")
}

/// Скрипт опроса: есть ли для пути включённое входящее правило и какое.
fn probe_script(exe: &Path) -> String {
    let path = ps_quote(&exe.display().to_string());
    format!(
        "$ErrorActionPreference='SilentlyContinue'\n\
         $p = '{path}'\n\
         $f = Get-NetFirewallApplicationFilter | Where-Object {{ $_.Program -eq $p }}\n\
         if (-not $f) {{ 'NONE'; exit 0 }}\n\
         $r = $f | Get-NetFirewallRule | Where-Object {{ $_.Direction -eq 'Inbound' -and $_.Enabled -eq 'True' }}\n\
         if (-not $r) {{ 'NONE'; exit 0 }}\n\
         if ($r | Where-Object {{ $_.Action -eq 'Block' }}) {{ 'BLOCK'; exit 0 }}\n\
         if ($r | Where-Object {{ $_.Action -eq 'Allow' }}) {{ 'ALLOW'; exit 0 }}\n\
         'NONE'\n"
    )
}

/// Скрипт добавления разрешающего входящего правила для пути.
///
/// `-Profile Any` — потому что сеть может быть определена и как Public
/// (именно так было у владельца), и как Private/Domain. `-Enabled True`
/// обязателен: выключенное правило не пропускает ничего.
fn add_script(exe: &Path) -> String {
    let path = ps_quote(&exe.display().to_string());
    format!(
        "$ErrorActionPreference='Stop'\n\
         $p = '{path}'\n\
         New-NetFirewallRule -DisplayName 'King Orch - перенос профиля (LAN)' \
         -Direction Inbound -Program $p -Action Allow -Profile Any -Enabled True | Out-Null\n\
         'OK'\n"
    )
}

/// PowerShell принимает скрипт в base64 от UTF-16LE (`-EncodedCommand`).
///
/// Такой способ выбран сознательно: путь программы содержит пробелы
/// («King Orch»), а имя правила — кириллицу. Аргумент `-Command "…"` пришлось
/// бы экранировать под правила cmd.exe, и кириллица ломалась бы на разных
/// кодовых страницах; base64 переносит скрипт без искажений.
fn encode_powershell(script: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let mut utf16 = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    STANDARD.encode(utf16)
}

/// Запустить PowerShell и вернуть stdout. Ошибка — только если процесс не
/// стартовал или вернул ненулевой код: молчаливый пустой вывод запрещён.
///
/// Спавн — ТОЛЬКО через `platform_contract::silent_command` (CREATE_NO_WINDOW
/// на Windows): обычный `Command::new("powershell")` из GUI-процесса
/// показывал юзеру пустое окно консоли при каждом «Показать QR»
/// (инцидент 11.12.2026). Флаг здесь не ставится вручную и не забывается —
/// он зашит в единую точку контракта процессов.
#[cfg(windows)]
fn run_powershell(script: &str, elevated: bool) -> Result<String, String> {
    let encoded = encode_powershell(script);
    // Аргументы собираются в Vec<String>, а не в литерал из &str: в ветке с
    // UAC один из аргументов — вычисляемая строка, и смешивать &str с &String
    // в одном массиве значило бы полагаться на вывод типов там, где он не нужен.
    let args: Vec<String> = if elevated {
        // Одноразовый UAC: процесс не админ, напрямую правило не добавить.
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-Command".to_string(),
            // Start-Process -Wait обязателен: без него мы проверили бы
            // правило раньше, чем его создаст дочерний процесс.
            format!(
                "Start-Process -FilePath powershell -Verb RunAs -Wait -ArgumentList \
                 '-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-EncodedCommand','{encoded}'"
            ),
        ]
    } else {
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-EncodedCommand".to_string(),
            encoded,
        ]
    };
    let output = platform_contract::silent_command("powershell").args(&args).output()
    .map_err(|e| format!("не удалось запустить PowerShell: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "PowerShell завершился с ошибкой ({}): {}{}",
            output.status,
            stderr.trim(),
            if stdout.trim().is_empty() {
                String::new()
            } else {
                format!(" | {}", stdout.trim())
            }
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Проверить/добавить разрешающее входящее правило для указанного exe.
#[cfg(windows)]
pub fn ensure_inbound_rule(exe: &Path) -> Result<RuleState, String> {
    match parse_probe(&run_powershell(&probe_script(exe), false)?) {
        Probe::Allow => Ok(RuleState::Present),
        // Block сильнее Allow в порядке обработки фильтров Windows, поэтому
        // добавлять Allow поверх Block бессмысленно — нужен человек.
        Probe::Block => Err(format!(
            "в брандмауэре есть БЛОКИРУЮЩЕЕ входящее правило для {} — оно сильнее любого разрешения. \
             Удалите его вручную: Get-NetFirewallApplicationFilter | Where-Object {{ $_.Program -eq '{}' }} | Get-NetFirewallRule | Remove-NetFirewallRule",
            exe.display(),
            ps_quote(&exe.display().to_string())
        )),
        Probe::None => {
            let script = add_script(exe);
            // Сначала напрямую: если процесс уже с правами администратора,
            // UAC не нужен и пользователь не увидит лишнего окна.
            let direct = run_powershell(&script, false);
            if direct.is_ok() {
                if parse_probe(&run_powershell(&probe_script(exe), false)?) == Probe::Allow {
                    return Ok(RuleState::Added);
                }
            }
            // Прямая попытка не дала правила — одноразовый UAC.
            let elevated = run_powershell(&script, true);
            if let Err(e) = &elevated {
                log::warn!("[firewall] добавление правила с повышением не удалось: {}", e);
            }
            if parse_probe(&run_powershell(&probe_script(exe), false)?) == Probe::Allow {
                return Ok(RuleState::Added);
            }
            Err(format!(
                "не удалось добавить правило брандмауэра для {}. Добавьте вручную (от имени администратора): \
                 netsh advfirewall firewall add rule name=\"King Orch (перенос профиля)\" dir=in action=allow program=\"{}\" enable=yes profile=any",
                exe.display(),
                exe.display()
            ))
        }
    }
}

/// Не Windows: правил брандмауэра Windows нет, ограничений на входящие нет.
#[cfg(not(windows))]
pub fn ensure_inbound_rule(_exe: &Path) -> Result<RuleState, String> {
    Ok(RuleState::NotApplicable)
}

/// Проверить/добавить правило для ТЕКУЩЕГО исполняемого файла.
///
/// На не-Windows `current_exe()` не вызывается вовсе: на Android это не путь к
/// программе, и спрашивать его незачем.
pub fn ensure_for_current_exe() -> Result<RuleState, String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()
            .map_err(|e| format!("не удалось определить путь программы: {}", e))?;
        ensure_inbound_rule(&exe)
    }
    #[cfg(not(windows))]
    {
        Ok(RuleState::NotApplicable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_markers_are_classified() {
        assert_eq!(parse_probe("ALLOW\n"), Probe::Allow);
        assert_eq!(parse_probe("BLOCK"), Probe::Block);
        assert_eq!(parse_probe("NONE"), Probe::None);
    }

    /// PowerShell может напечатать предупреждение перед маркером — оно не
    /// должно превращаться в «правил нет» или, хуже, в «разрешено».
    #[test]
    fn probe_ignores_leading_noise() {
        assert_eq!(
            parse_probe("WARNING: module import failed\nALLOW\n"),
            Probe::Allow
        );
        assert_eq!(parse_probe(""), Probe::None);
        assert_eq!(parse_probe("что-то постороннее"), Probe::None);
    }

    /// Путь с пробелами и кириллицей обязан доехать до PowerShell без
    /// искажений: именно так выглядит реальный путь установки.
    #[test]
    fn encoded_command_roundtrips_cyrillic_and_spaces() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};

        let script = "Write-Output 'D:\\Programs\\King Orch\\king_orch.exe'";
        let encoded = encode_powershell(script);
        let bytes = STANDARD.decode(&encoded).expect("base64 обязан декодироваться");
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), script);

        let with_cyrillic = "New-NetFirewallRule -DisplayName 'King Orch - перенос профиля (LAN)'";
        let encoded = encode_powershell(with_cyrillic);
        let bytes = STANDARD.decode(&encoded).unwrap();
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), with_cyrillic);
    }

    /// Одинарная кавычка в пути не должна разрывать литерал PowerShell.
    #[test]
    fn quote_in_path_is_escaped() {
        assert_eq!(ps_quote("D:\\it's\\app.exe"), "D:\\it''s\\app.exe");
        assert!(probe_script(Path::new("D:\\it's\\app.exe")).contains("it''s"));
        assert!(add_script(Path::new("D:\\it's\\app.exe")).contains("it''s"));
    }

    /// Правило ищется по пути exe, поэтому скрипт обязан содержать именно
    /// путь, а не имя правила: иначе dev-копия и установленная копия
    /// «разрешали» бы друг друга.
    #[test]
    fn probe_targets_program_path() {
        let script = probe_script(Path::new("D:\\Programs\\King Orch\\king_orch.exe"));
        assert!(script.contains("Get-NetFirewallApplicationFilter"));
        assert!(script.contains("D:\\Programs\\King Orch\\king_orch.exe"));
        assert!(script.contains("$_.Program -eq $p"));
        assert!(script.contains("-eq 'Inbound'"));
    }

    /// Добавляющее правило обязано быть включённым и покрывать все профили:
    /// у владельца сеть определена как Public, и правило только для Private
    /// не помогло бы.
    #[test]
    fn add_script_covers_all_profiles_and_is_enabled() {
        let script = add_script(Path::new("C:\\app\\king_orch.exe"));
        assert!(script.contains("-Direction Inbound"));
        assert!(script.contains("-Action Allow"));
        assert!(script.contains("-Profile Any"));
        assert!(script.contains("-Enabled True"));
    }

    /// На не-Windows правил брандмауэра Windows нет — состояние обязано быть
    /// NotApplicable, а не Present: иначе UI молчал бы о платформе.
    #[cfg(not(windows))]
    #[test]
    fn non_windows_is_not_applicable() {
        assert_eq!(
            ensure_for_current_exe().unwrap(),
            RuleState::NotApplicable
        );
    }
}
