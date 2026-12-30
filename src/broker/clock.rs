//! The clock of a real trading day: New York time within the session, waiting for the open and the next minute, and
//! whether somebody stopped all orders. It asks no broker and sends nothing.

use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use super::run::World;
use crate::{
    Fault,
    calendar::Date,
    timing::{MINUTE, OPEN, Time},
};

const PAUSE: Duration = Duration::from_secs(2);

/// The system's time in Unix seconds, or a fault if it is before 1970.
pub fn now() -> Result<i64, Fault> {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Fault::Input("the clock is before 1970".into()))?;
    i64::try_from(since.as_secs()).map_err(|_| Fault::Input("the clock is too far ahead".into()))
}

/// The clock of one day of trading. The time and sleeping can be replaced in a test.
#[derive(Debug)]
pub struct Wall<N, S> {
    day: Date,
    halt: PathBuf,
    open: i64,
    close: i64,
    now: N,
    sleep: S,
    /// The latest Unix time this clock has seen or reported, so a clock that goes back never takes the day back.
    latest: Option<i64>,
}

impl<N, S> Wall<N, S>
where
    N: FnMut() -> i64,
    S: FnMut(Duration),
{
    /// The clock of `day`. A day without a session is a fault.
    pub fn new(day: Date, halt: PathBuf, now: N, sleep: S) -> Result<Self, Fault> {
        let (open, close) = day
            .session()?
            .ok_or_else(|| Fault::Input("there is no trading on this day".into()))?;
        Ok(Self {
            day,
            halt,
            open,
            close,
            now,
            sleep,
            latest: None,
        })
    }

    /// Sleeps until the open, and returns at once after it.
    pub fn wait(&mut self) {
        let current = self.current();
        if current < self.open {
            let wait = u64::try_from(self.open - current).unwrap_or(u64::MAX);
            (self.sleep)(Duration::from_secs(wait));
            self.latest = Some(self.latest.map_or(self.open, |latest| latest.max(self.open)));
        }
    }

    fn current(&mut self) -> i64 {
        let raw = (self.now)();
        let current = self.latest.map_or(raw, |latest| latest.max(raw));
        self.latest = Some(current);
        current
    }
}

impl<N, S> World for Wall<N, S>
where
    N: FnMut() -> i64,
    S: FnMut(Duration),
{
    fn time(&mut self) -> Option<Time> {
        let current = self.current();
        if current >= self.close {
            return None;
        }
        let since_midnight = current - (self.open - i64::from(OPEN));
        Some(Time::try_from(since_midnight).unwrap_or(0))
    }

    fn minute(&mut self) {
        // The actual clock, not the latest time reported: after a rollback the day stays where it was, but the wait
        // still ends at the next whole minute of the clock there is now.
        let current = (self.now)();
        if current >= self.close {
            return;
        }
        let minute = i64::from(MINUTE);
        let next = (current.div_euclid(minute) + 1) * minute;
        let target = next.min(self.close);
        let wait = u64::try_from(target - current).unwrap_or(0);
        if wait > 0 {
            (self.sleep)(Duration::from_secs(wait));
        }
    }

    fn pause(&mut self) {
        (self.sleep)(PAUSE);
    }

    fn halted(&mut self) -> Result<bool, Fault> {
        crate::halt::halted(self.day, &self.halt)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    use super::*;

    fn day(text: &str) -> Result<Date, Fault> {
        Date::parse(text)
    }

    fn missing_halt() -> PathBuf {
        std::env::temp_dir().join(format!("ne-crucible-halt-{}", uuid::Uuid::new_v4()))
    }

    /// A clock whose `now` and `sleep` are invented. Sleeping moves `now` forward.
    struct Fake {
        now: Rc<Cell<i64>>,
        slept: Rc<RefCell<Vec<Duration>>>,
    }

    impl Fake {
        fn new(at: i64) -> Self {
            Self {
                now: Rc::new(Cell::new(at)),
                slept: Rc::new(RefCell::new(Vec::new())),
            }
        }

        fn wall(&self, day: Date) -> Result<Wall<impl FnMut() -> i64 + use<>, impl FnMut(Duration) + use<>>, Fault> {
            let read = self.now.clone();
            let moving = self.now.clone();
            let record = self.slept.clone();
            Wall::new(
                day,
                missing_halt(),
                move || read.get(),
                move |wait| {
                    record.borrow_mut().push(wait);
                    moving.set(moving.get() + i64::try_from(wait.as_secs()).unwrap_or(0));
                },
            )
        }

        fn sleeps(&self) -> Vec<Duration> {
            self.slept.borrow().clone()
        }
    }

    #[test]
    fn a_winter_or_summer_open_is_not_the_utc_open() -> Result<(), Fault> {
        let winter = day("2026-12-30")?;
        let mut winter_clock = Fake::new(1_798_641_000).wall(winter)?;
        assert_eq!(winter_clock.time(), Some(34_200));
        let mut closed = Fake::new(1_798_664_400).wall(winter)?;
        assert_eq!(closed.time(), None);

        let summer = day("2026-07-01")?;
        let mut summer_clock = Fake::new(1_782_912_600).wall(summer)?;
        assert_eq!(summer_clock.time(), Some(34_200));
        Ok(())
    }

    #[test]
    fn an_early_close_is_not_sixteen_hundred() -> Result<(), Fault> {
        let mut wall = Fake::new(1_798_135_200).wall(day("2026-12-24")?)?;
        assert_eq!(wall.time(), None);
        Ok(())
    }

    #[test]
    fn a_day_without_a_session_has_a_clock() -> Result<(), Fault> {
        assert!(Wall::new(day("2026-12-25")?, missing_halt(), || 0, |_| {}).is_err());
        Ok(())
    }

    #[test]
    fn a_minute_sleeps_past_the_next_minute_or_the_close() -> Result<(), Fault> {
        let fake = Fake::new(1_798_641_020);
        let mut wall = fake.wall(day("2026-12-30")?)?;
        wall.minute();
        assert_eq!(fake.sleeps(), [Duration::from_secs(40)]);

        let fake = Fake::new(1_798_664_390);
        let mut wall = fake.wall(day("2026-12-30")?)?;
        wall.minute();
        assert_eq!(fake.sleeps(), [Duration::from_secs(10)]);
        Ok(())
    }

    #[test]
    fn a_clock_that_goes_back_an_hour_does_not_make_the_day_longer() -> Result<(), Fault> {
        let fake = Fake::new(1_798_663_000);
        let mut wall = fake.wall(day("2026-12-30")?)?;
        let late = wall.time();
        fake.now.set(fake.now.get() - 3600);
        assert_eq!(wall.time(), late, "the day stays where it was");
        let close = 1_798_664_400;
        fake.now.set(close);
        assert_eq!(wall.time(), None);
        fake.now.set(close - 3600);
        assert_eq!(wall.time(), None, "the closed day doesn't open again");
        Ok(())
    }

    #[test]
    fn a_clock_that_goes_back_an_hour_does_not_poll_every_second() -> Result<(), Fault> {
        let fake = Fake::new(1_798_664_399);
        let mut wall = fake.wall(day("2026-12-30")?)?;
        assert_eq!(wall.time(), Some(15 * 3600 + 59 * 60 + 59));
        fake.now.set(fake.now.get() - 3600);
        wall.minute();
        assert_eq!(fake.sleeps(), [Duration::from_secs(1)]);
        fake.slept.borrow_mut().clear();
        wall.minute();
        assert_eq!(fake.sleeps(), [Duration::from_secs(60)]);
        Ok(())
    }

    #[test]
    fn waiting_before_the_open_sleeps_until_the_open_and_not_after_it() -> Result<(), Fault> {
        let open = 1_798_641_000;
        let fake = Fake::new(open - 120);
        let mut wall = fake.wall(day("2026-12-30")?)?;
        wall.wait();
        assert_eq!(fake.sleeps(), [Duration::from_secs(120)]);
        fake.slept.borrow_mut().clear();
        wall.wait();
        assert!(fake.sleeps().is_empty());
        Ok(())
    }

    #[test]
    fn a_freeze_is_seen() -> Result<(), Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-halt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder)?;
        let halt = folder.join("halt");
        let winter = day("2026-12-30")?;
        let mut wall = Wall::new(winter, halt.clone(), || 1_798_641_000, |_| {})?;
        assert!(!wall.halted()?);
        std::fs::write(&halt, "2026-12-30")?;
        assert!(wall.halted()?);
        std::fs::remove_dir_all(&folder)?;
        Ok(())
    }

    #[test]
    fn pause_sleeps_two_seconds() -> Result<(), Fault> {
        let fake = Fake::new(1_798_641_000);
        let mut wall = fake.wall(day("2026-12-30")?)?;
        wall.pause();
        assert_eq!(fake.sleeps(), [Duration::from_secs(2)]);
        Ok(())
    }

    #[test]
    fn the_system_clock_is_read_as_unix_seconds() -> Result<(), Fault> {
        assert!(now()? > 0);
        Ok(())
    }
}
