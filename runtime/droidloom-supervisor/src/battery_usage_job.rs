//! «Настройки» Android каждый час собирают историю расхода батареи: точный
//! будильник `RTC_WAKEUP` на начало часа будит из сна весь хост. В ячейке эта
//! история бесполезна. Будильник ставят только два приёмника «Настроек»
//! (`PeriodicJobManager.refreshJob` из `BootBroadcastReceiver` и самого
//! `PeriodicJobReceiver`), поэтому при каждом запуске ячейки они выключаются,
//! а уже стоящий будильник снимается остановкой «Настроек». Выключенные
//! компоненты Android помнит сам, но `shell` их менять не может — только root.

use std::os::fd::OwnedFd;
use std::process::Stdio;

use async_io::Async;

use super::host_lock::{self, RETRY, Watch};
use super::{ControlError, android_boot_snapshot, diagnostics};
use crate::CellSpec;

const SETTINGS: &str = "com.android.settings";
const RECEIVERS: [&str; 2] = [
    "com.android.settings/.fuelgauge.batteryusage.BootBroadcastReceiver",
    "com.android.settings/.fuelgauge.batteryusage.PeriodicJobReceiver",
];
/// Строка будильника в списке ожидающих (`dumpsys alarm`); в истории снятых
/// будильников тег стоит в одной строке с типом.
const PENDING_ALARM: &str = "tag=*walarm*:com.android.settings.battery.action.PERIODIC_JOB_UPDATE";

pub(super) fn start(spec: &CellSpec) -> Option<Watch> {
    let spec = spec.clone();
    host_lock::spawn("battery-usage-job", move |stop| async move {
        run(&spec, &stop).await;
    })
}

async fn run(spec: &CellSpec, stop: &Async<OwnedFd>) {
    let mut last = String::new();
    loop {
        // Пока Android не готов, ждём молча. Отказ готового Android не
        // повторяется: каждая попытка — несколько процессов в ячейке, а
        // отказавший раз откажет и дальше.
        match android_boot_snapshot(spec) {
            Ok((Some(init), None)) => {
                if let Err(error) = retire(|args| run_in_cell(init, args)) {
                    eprintln!("Android battery usage job: {error}");
                }
                return;
            }
            Err(error) if error.to_string() != last => {
                last = error.to_string();
                eprintln!("Android battery usage job: {last}");
            }
            _ => {}
        }
        if host_lock::wait(stop, RETRY).await {
            return;
        }
    }
}

fn retire(
    mut run: impl FnMut(&[&str]) -> Result<String, ControlError>,
) -> Result<(), ControlError> {
    for receiver in RECEIVERS {
        let output = run(&[
            "/system/bin/cmd",
            "package",
            "disable",
            "--user",
            "0",
            receiver,
        ])?;
        if !output.contains("new state: disabled") {
            return Err(ControlError::Invalid(format!(
                "Android did not disable {receiver}: {}",
                output.trim()
            )));
        }
    }
    let alarms = run(&["/system/bin/dumpsys", "alarm"])?;
    if alarms.lines().any(|line| line.trim() == PENDING_ALARM) {
        run(&[
            "/system/bin/cmd",
            "activity",
            "force-stop",
            "--user",
            "0",
            SETTINGS,
        ])?;
    }
    Ok(())
}

fn run_in_cell(init: u32, args: &[&str]) -> Result<String, ControlError> {
    let mut command = droidloom_cpu_placement::command("/usr/bin/timeout");
    command
        .args(["--kill-after=1s", "10s", "/usr/bin/nsenter", "--target"])
        .arg(init.to_string())
        .args([
            "--mount", "--uts", "--ipc", "--net", "--pid", "--cgroup", "--root", "--wd", "--env",
            "--",
        ])
        .args(args);
    diagnostics::capture_with_stdin(&mut command, Stdio::null())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Фрагмент `dumpsys alarm` с планшета: будильник ждёт начала часа.
    const ALARM_PENDING: &str = "\
    RTC_WAKEUP #11: Alarm{f3ea375 type 0 origWhen 1796223600000 whenElapsed 194101700 com.android.settings}
      tag=*walarm*:com.android.settings.battery.action.PERIODIC_JOB_UPDATE
      type=RTC_WAKEUP origWhen=2026-12-02 15:00:00.000 window=0 exactAllowReason=policy_permission repeatInterval=0 count=0 flags=0x9
";
    /// После остановки «Настроек» тег остаётся только в истории снятых.
    const ALARM_REMOVED: &str = "\
  Removal history:
    1000:
          type=RTC_WAKEUP tag=*walarm*:com.android.settings.battery.action.PERIODIC_JOB_UPDATE
          #2: Reason=alarm_cancelled elapsed=-20s988ms rtc=2026-12-02 14:35:59.407
";

    fn disabled(component: &str) -> String {
        format!("Component {{{component}}} new state: disabled\n")
    }

    /// Android с заданным выводом `dumpsys alarm`; возвращает сделанные вызовы.
    fn android(alarms: &str) -> (Result<(), ControlError>, Vec<Vec<String>>) {
        let mut calls = Vec::new();
        let result = retire(|args| {
            calls.push(args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
            Ok(match args[1] {
                "package" => disabled(args[5]),
                "alarm" => alarms.to_owned(),
                _ => String::new(),
            })
        });
        (result, calls)
    }

    #[test]
    fn first_start_disables_the_receivers_and_drops_the_hourly_alarm() {
        let (result, calls) = android(ALARM_PENDING);
        assert!(result.is_ok());
        assert_eq!(calls.len(), 4);
        for (call, receiver) in calls.iter().zip(RECEIVERS) {
            assert_eq!(call[1..5], ["package", "disable", "--user", "0"]);
            assert_eq!(call[5], receiver);
        }
        assert_eq!(calls[2], ["/system/bin/dumpsys", "alarm"]);
        assert_eq!(
            calls[3],
            [
                "/system/bin/cmd",
                "activity",
                "force-stop",
                "--user",
                "0",
                SETTINGS
            ]
        );
    }

    #[test]
    fn later_starts_leave_settings_running_when_no_alarm_waits() {
        for alarms in [ALARM_REMOVED, ""] {
            let (result, calls) = android(alarms);
            assert!(result.is_ok());
            assert!(
                !calls
                    .iter()
                    .any(|call| call.contains(&"force-stop".to_owned()))
            );
        }
    }

    #[test]
    fn a_refused_disable_is_reported_and_settings_is_not_stopped() {
        let mut calls = 0;
        let result = retire(|args| {
            calls += 1;
            assert_eq!(args[1], "package");
            Ok("Exception occurred while executing 'disable':\n\
                java.lang.SecurityException: Shell cannot change component state\n"
                .into())
        });
        let error = result.unwrap_err().to_string();
        assert!(error.contains("BootBroadcastReceiver"));
        assert_eq!(calls, 1);
    }
}
