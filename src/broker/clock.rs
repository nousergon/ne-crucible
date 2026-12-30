//! The clock of a trading day that is going on.

use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use super::{halt, run::World};
use crate::{
    Fault,
    calendar::{Date, OPEN},
    timing::Time,
};

/// Unix seconds according to the system clock.
pub fn now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(since) => since.as_secs() as i64,
        Err(e) => -(e.duration().as_nanos().div_ceil(1_000_000_000) as i64),
    }
}

pub struct Wall<N, S> {
    day: Date,
    halt: PathBuf,
    now: N,
    sleep: S,
    open: i64,
    close: i64,
    latest: Option<i64>,
    over: bool,
}

impl<N: FnMut() -> i64, S: FnMut(Duration)> Wall<N, S> {
    pub fn new(day: Date, halt: PathBuf, now: N, sleep: S) -> Result<Self, Fault> {
        let (open, close) = day
            .session()?
            .ok_or_else(|| Fault::Input("the day has no session".into()))?;
        Ok(Self {
            day,
            halt,
            now,
            sleep,
            open,
            close,
            latest: None,
            over: false,
        })
    }

    /// A reading while waiting can end the day. Only `time` advances the last time reported.
    fn read(&mut self) -> i64 {
        let now = (self.now)();
        if now >= self.close || self.latest.is_some_and(|latest| now < latest - 120) {
            self.over = true;
        }
        now
    }

    pub fn wait(&mut self) {
        loop {
            let now = self.read();
            if now >= self.open {
                return;
            }
            (self.sleep)(Duration::from_secs(self.open.abs_diff(now)));
        }
    }
}

impl<N: FnMut() -> i64, S: FnMut(Duration)> World for Wall<N, S> {
    fn time(&mut self) -> Option<Time> {
        if self.over {
            return None;
        }
        let now = self.read();
        if self.over || now < self.open {
            return None;
        }
        let latest = self.latest.map_or(now, |last| last.max(now));
        self.latest = Some(latest);
        Some(OPEN + (latest - self.open) as Time)
    }

    fn minute(&mut self) {
        let now = self.read();
        if !self.over {
            let seconds = 60 - now.rem_euclid(60);
            (self.sleep)(Duration::from_secs((seconds as u64).min(self.close.abs_diff(now))));
        }
    }

    fn pause(&mut self) {
        (self.sleep)(Duration::from_secs(2));
    }

    fn halted(&mut self) -> Result<bool, Fault> {
        halt::halted(&self.halt, self.day)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const DAY: &str = "2026-12-30";
    const START: i64 = 1_798_641_000; // 14:30 UTC
    const END: i64 = 1_798_664_400; // 21:00 UTC

    fn wall(
        day: &str,
        readings: &[i64],
        sleeps: &mut Vec<Duration>,
    ) -> Wall<impl FnMut() -> i64, impl FnMut(Duration)> {
        let mut readings = readings.iter().copied();
        Wall::new(
            Date::parse(day).unwrap(),
            PathBuf::new(),
            move || readings.next().unwrap(),
            |d| sleeps.push(d),
        )
        .unwrap()
    }

    #[test]
    fn a_holiday_gets_a_clock() {
        let day = Date::parse("2026-12-25").unwrap();
        assert!(Wall::new(day, PathBuf::new(), || START, |_| {}).is_err());
    }

    #[test]
    fn orders_can_go_before_the_open_or_again_after_the_close() {
        let mut sleeps = Vec::new();
        let mut clock = wall(DAY, &[START - 1, START, END, END - 1], &mut sleeps);
        assert_eq!(clock.time(), None);
        assert_eq!(clock.time(), Some(34200));
        assert_eq!(clock.time(), None);
        assert_eq!(clock.time(), None);
    }

    #[test]
    fn summer_opens_an_hour_late_or_christmas_eve_trades_past_one() {
        assert_eq!(wall("2026-07-01", &[1_782_912_600], &mut vec![]).time(), Some(34200));
        assert_eq!(wall("2026-12-24", &[1_798_135_200], &mut vec![]).time(), None);
    }

    #[test]
    fn waiting_a_whole_minute_misses_the_turn_or_the_close() {
        let mut sleeps = Vec::new();
        let mut clock = wall(DAY, &[START, START + 20, END - 10, END, END - 1], &mut sleeps);
        for _ in 0..4 {
            clock.minute();
        }
        assert_eq!(clock.time(), None);
        clock.pause();
        drop(clock);
        assert_eq!(sleeps, [60, 40, 10, 2].map(Duration::from_secs));
    }

    #[test]
    fn a_small_step_back_rewinds_trading_or_shortens_the_wait() {
        let mut sleeps = Vec::new();
        let mut clock = wall(
            DAY,
            &[START + 170, START + 140, START + 140, START + 50, START + 49],
            &mut sleeps,
        );
        assert_eq!(clock.time(), Some(34370));
        assert_eq!(clock.time(), Some(34370));
        clock.minute();
        assert_eq!(clock.time(), Some(34370));
        assert_eq!(clock.time(), None);
        drop(clock);
        assert_eq!(sleeps, [Duration::from_secs(40)]);
    }

    #[test]
    fn trading_resumes_after_the_clock_lost_an_hour() {
        let mut sleeps = Vec::new();
        let mut clock = wall(DAY, &[START + 3600, START, START + 3600], &mut sleeps);
        assert!(clock.time().is_some());
        assert_eq!(clock.time(), None);
        assert_eq!(clock.time(), None);
    }

    #[test]
    fn waiting_ends_before_the_open_when_the_clock_goes_back() {
        let mut sleeps = Vec::new();
        let mut clock = wall(DAY, &[START - 10, START - 30, START, START + 1], &mut sleeps);
        clock.wait();
        assert_eq!(clock.time(), Some(34201));
        drop(clock);
        assert_eq!(sleeps, [10, 30].map(Duration::from_secs));
    }

    #[test]
    fn a_freeze_after_the_clock_started_goes_unseen() -> Result<(), Fault> {
        let path = std::env::temp_dir().join(format!("ne-crucible-clock-{}", uuid::Uuid::new_v4()));
        let mut clock = Wall::new(Date::parse(DAY)?, path.clone(), || START, |_| {})?;
        assert!(!clock.halted()?);
        fs::write(&path, r#"{"mode":"freeze"}"#)?;
        let halted = clock.halted();
        fs::remove_file(path)?;
        assert!(halted?);
        Ok(())
    }
}
