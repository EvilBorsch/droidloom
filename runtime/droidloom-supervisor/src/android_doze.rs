//! Doze Android (`DeviceIdleController`) включается, когда экран Android погашен
//! и Android не на зарядке, и отключает сеть приложениям вне белого списка до
//! окон обслуживания. В ячейке экран Android гаснет и при работающем хосте —
//! когда ни одно его окно не видно, — а Telegram без GMS держит своё соединение
//! и получал бы сообщения с опозданием на минуты и часы. Питанием управляет
//! хост: пока он спит, Android заморожен целиком, так что Doze ничего не
//! сберегает. Образ включает Doze (`config_enableAutoPowerModes`), и каждый
//! `system_server` читает это заново при старте, поэтому Doze выключается для
//! каждого нового `system_server`, а не один раз на запуск ячейки.

use std::os::fd::OwnedFd;

use async_io::Async;
use futures_lite::future;

use super::host_lock::{self, RETRY, Watch};
use super::{ControlError, android_boot_snapshot, run_in_cell};
use crate::CellSpec;

pub(super) fn start(spec: &CellSpec) -> Option<Watch> {
    let spec = spec.clone();
    host_lock::spawn("android-doze", move |stop| async move {
        run(&spec, &stop).await;
    })
}

async fn run(spec: &CellSpec, stop: &Async<OwnedFd>) {
    // Сокет управления того `system_server`, которому Doze уже выключали:
    // новый `system_server` создаёт свой.
    let mut done = None;
    let mut changes = None;
    let mut last = String::new();
    loop {
        let handled = match android_boot_snapshot(spec) {
            Ok((Some(init), None)) => {
                let endpoint = host_lock::endpoint(init);
                if endpoint != done {
                    // Отказ не повторяется до следующего `system_server`: каждая
                    // попытка — несколько процессов в ячейке.
                    if let Err(error) = turn_off(|args| run_in_cell(init, args)) {
                        eprintln!("Android Doze: {error}");
                    }
                    done = endpoint;
                    if changes.is_none() {
                        changes = host_lock::changes(init);
                    }
                }
                true
            }
            Err(error) => {
                if error.to_string() != last {
                    last = error.to_string();
                    eprintln!("Android Doze: {last}");
                }
                false
            }
            Ok(_) => false,
        };
        let stopped = match &changes {
            Some(changes) if handled => {
                future::or(
                    async {
                        let _ = stop.readable().await;
                        true
                    },
                    async {
                        let _ = changes.readable().await;
                        host_lock::drain(changes);
                        false
                    },
                )
                .await
            }
            _ => host_lock::wait(stop, RETRY).await,
        };
        if stopped {
            return;
        }
    }
}

fn turn_off(
    mut run: impl FnMut(&[&str]) -> Result<String, ControlError>,
) -> Result<(), ControlError> {
    let reply = run(&["/system/bin/cmd", "deviceidle", "disable", "all"])?;
    let state = run(&["/system/bin/dumpsys", "deviceidle"])?;
    let off = |mode: &str| {
        state
            .split_whitespace()
            .any(|word| word == format!("{mode}=false"))
    };
    if off("mLightEnabled") && off("mDeepEnabled") {
        Ok(())
    } else {
        Err(ControlError::Invalid(format!(
            "Doze is still enabled: {}",
            reply.trim()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Фрагменты `dumpsys deviceidle` с планшета: до выключения и после.
    const DOZE_ON: &str = "\
  mLightEnabled=true  mDeepEnabled=true
  mForceIdle=false
  mCharging=false
  mState=IDLE_PENDING mLightState=IDLE
";
    const DOZE_OFF: &str = "\
  mLightEnabled=false  mDeepEnabled=false
  mForceIdle=false
  mCharging=false
  mState=ACTIVE mLightState=ACTIVE
";

    /// Android с заданными ответами; возвращает итог и сделанные вызовы.
    fn android(reply: &str, state: &str) -> (Result<(), ControlError>, Vec<Vec<String>>) {
        let mut calls = Vec::new();
        let result = turn_off(|args| {
            calls.push(args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
            Ok(match args[0] {
                "/system/bin/cmd" => reply.to_owned(),
                _ => state.to_owned(),
            })
        });
        (result, calls)
    }

    #[test]
    fn a_new_system_server_loses_light_and_deep_doze() {
        let (result, calls) = android(
            "Deep idle mode disabled\nLight idle mode disabled\n",
            DOZE_OFF,
        );
        assert!(result.is_ok());
        assert_eq!(
            calls,
            [
                vec!["/system/bin/cmd", "deviceidle", "disable", "all"],
                vec!["/system/bin/dumpsys", "deviceidle"],
            ]
        );
    }

    #[test]
    fn doze_already_off_is_no_failure() {
        let (result, _) = android("", DOZE_OFF);
        assert!(result.is_ok());
    }

    #[test]
    fn doze_left_on_is_reported_with_androids_reply() {
        let reply = "Security exception: Neither user 2000 nor current process has \
                     android.permission.DEVICE_POWER.\n";
        let (result, _) = android(reply, DOZE_ON);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Doze is still enabled"));
        assert!(error.contains("DEVICE_POWER"));
    }

    #[test]
    fn deep_doze_alone_left_on_is_reported() {
        let state = "  mLightEnabled=false  mDeepEnabled=true\n";
        let (result, _) = android("Light idle mode disabled\n", state);
        assert!(result.is_err());
    }
}
