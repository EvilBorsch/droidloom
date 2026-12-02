//! Экран Android: включён, пока включён экран хоста и на нём видно окно
//! Android. Когда окон Android не видно (их нет, все свёрнуты или Denial
//! пометил их `suspended`) дольше `HIDDEN_GRACE`, Android получает «экран
//! выключен», как при погашенном экране хоста: `SurfaceFlinger` и приложения
//! перестают рисовать в фоне. Видимое окно включает экран сразу.

use std::time::{Duration, Instant};

pub(super) const HIDDEN_GRACE: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
pub(super) struct DisplayPower {
    host: Option<bool>,
    hidden_since: Option<Instant>,
    /// Что Android получил последним; `None` — неизвестно.
    published: Option<bool>,
}

impl DisplayPower {
    pub fn set_host(&mut self, powered: Option<bool>) {
        self.host = powered;
    }

    pub fn set_shown(&mut self, shown: bool, now: Instant) {
        if shown {
            self.hidden_since = None;
        } else {
            self.hidden_since.get_or_insert(now);
        }
    }

    /// Android будит себя сам при запуске приложения (`droidloom:launch`) и
    /// поднимает задачу, окно которой может быть ещё скрыто. Его состояние
    /// становится неизвестным, а скрытым окнам снова даётся полная задержка,
    /// чтобы Android не уснул, пока Denial показывает окно.
    pub fn android_may_wake(&mut self, now: Instant) {
        self.published = None;
        if self.hidden_since.is_some() {
            self.hidden_since = Some(now);
        }
    }

    /// Состояние, которое нужно сообщить Android, если оно изменилось.
    pub fn pending(&self, now: Instant) -> Option<bool> {
        let host = self.host?;
        let powered = host
            && self
                .hidden_since
                .is_none_or(|since| now < since + HIDDEN_GRACE);
        (self.published != Some(powered)).then_some(powered)
    }

    pub fn published(&mut self, powered: bool) {
        self.published = Some(powered);
    }

    pub fn forget_published(&mut self) {
        self.published = None;
    }

    /// Когда истечёт задержка скрытых окон. Прошедший срок не возвращается,
    /// иначе цикл опроса крутился бы без сна, пока Android не подключён.
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        let due = self.hidden_since? + HIDDEN_GRACE;
        (self.host == Some(true) && self.published != Some(false) && due > now).then_some(due)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    /// Android подключён, экран хоста включён, Telegram открыт.
    fn connected(start: Instant) -> DisplayPower {
        let mut power = DisplayPower::default();
        power.set_host(Some(true));
        power.set_shown(true, start);
        assert_eq!(power.pending(start), Some(true));
        power.published(true);
        power
    }

    #[test]
    fn hidden_windows_turn_android_off_after_the_grace_and_a_shown_window_at_once() {
        let start = Instant::now();
        let mut power = connected(start);
        assert_eq!(power.deadline(start), None);

        // Telegram свернули: экран Android ещё включён 30 с.
        power.set_shown(false, secs(start, 10));
        assert_eq!(power.pending(secs(start, 39)), None);
        assert_eq!(power.deadline(secs(start, 39)), Some(secs(start, 40)));
        // Повторные проверки без изменений не сдвигают срок.
        power.set_shown(false, secs(start, 39));
        assert_eq!(power.pending(secs(start, 40)), Some(false));
        power.published(false);
        assert_eq!(power.deadline(secs(start, 41)), None);
        assert_eq!(power.pending(secs(start, 600)), None);

        // Окно снова видно: экран включается без задержки.
        power.set_shown(true, secs(start, 600));
        assert_eq!(power.pending(secs(start, 600)), Some(true));
        power.published(true);
        assert_eq!(power.deadline(secs(start, 600)), None);
    }

    #[test]
    fn a_window_shown_within_the_grace_keeps_android_on() {
        let start = Instant::now();
        let mut power = connected(start);
        power.set_shown(false, secs(start, 5));
        power.set_shown(true, secs(start, 20));
        assert_eq!(power.pending(secs(start, 40)), None);
        assert_eq!(power.deadline(secs(start, 40)), None);

        // Новая задержка считается от нового скрытия.
        power.set_shown(false, secs(start, 50));
        assert_eq!(power.pending(secs(start, 79)), None);
        assert_eq!(power.pending(secs(start, 80)), Some(false));
    }

    #[test]
    fn host_screen_off_turns_android_off_at_once_and_on_only_with_a_shown_window() {
        let start = Instant::now();
        let mut power = connected(start);
        power.set_host(Some(false));
        assert_eq!(power.pending(start), Some(false));
        power.published(false);
        assert_eq!(power.deadline(start), None);

        // Экран хоста загорелся с видимым окном Android.
        power.set_host(Some(true));
        assert_eq!(power.pending(secs(start, 1)), Some(true));
        power.published(true);

        // Окно свернули, затем погас экран хоста: выключено сразу.
        power.set_shown(false, secs(start, 2));
        power.set_host(Some(false));
        assert_eq!(power.pending(secs(start, 3)), Some(false));
        power.published(false);
        assert_eq!(power.deadline(secs(start, 3)), None);

        // Экран хоста загорелся после задержки, окон всё ещё не видно: Android
        // остаётся выключенным и не включается на миг.
        power.set_host(Some(true));
        assert_eq!(power.pending(secs(start, 60)), None);
        assert_eq!(power.deadline(secs(start, 60)), None);
    }

    #[test]
    fn host_screen_on_within_the_grace_keeps_android_on_until_the_grace_ends() {
        let start = Instant::now();
        let mut power = connected(start);
        power.set_shown(false, start);
        power.set_host(Some(false));
        assert_eq!(power.pending(secs(start, 1)), Some(false));
        power.published(false);
        // Экран хоста снова включился через 5 с после скрытия окна.
        power.set_host(Some(true));
        assert_eq!(power.pending(secs(start, 5)), Some(true));
        power.published(true);
        assert_eq!(power.deadline(secs(start, 5)), Some(secs(start, 30)));
        assert_eq!(power.pending(secs(start, 30)), Some(false));
    }

    #[test]
    fn unknown_host_power_publishes_nothing() {
        let start = Instant::now();
        let mut power = DisplayPower::default();
        power.set_shown(false, start);
        assert_eq!(power.pending(secs(start, 100)), None);
        assert_eq!(power.deadline(start), None);
        power.set_host(Some(true));
        assert_eq!(power.pending(secs(start, 100)), Some(false));
    }

    #[test]
    fn a_launch_while_android_sleeps_gets_the_full_grace_again() {
        let start = Instant::now();
        let mut power = connected(start);
        power.set_shown(false, start);
        assert_eq!(power.pending(secs(start, 30)), Some(false));
        power.published(false);

        // Запуск разбудил Android и поднял задачу, окно которой Denial ещё не
        // показал: Android не усыпляется сразу.
        power.android_may_wake(secs(start, 300));
        assert_eq!(power.pending(secs(start, 300)), Some(true));
        power.published(true);
        assert_eq!(power.deadline(secs(start, 300)), Some(secs(start, 330)));
        // Окно так и не показали: через 30 с Android снова выключен.
        assert_eq!(power.pending(secs(start, 330)), Some(false));
    }

    #[test]
    fn a_reconnected_android_hears_the_current_state_again() {
        let start = Instant::now();
        let mut power = connected(start);
        power.set_shown(false, start);
        assert_eq!(power.pending(secs(start, 30)), Some(false));
        power.published(false);
        power.forget_published();
        assert_eq!(power.pending(secs(start, 31)), Some(false));
    }

    #[test]
    fn an_elapsed_grace_is_no_deadline_while_android_cannot_hear_it() {
        let start = Instant::now();
        let mut power = DisplayPower::default();
        power.set_host(Some(true));
        power.set_shown(false, start);
        assert_eq!(power.deadline(secs(start, 29)), Some(secs(start, 30)));
        assert_eq!(power.deadline(secs(start, 31)), None);
        assert_eq!(power.pending(secs(start, 31)), Some(false));
    }
}
