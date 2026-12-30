//! Whether somebody stopped all orders.

use std::{fs, io::ErrorKind, path::Path};

use serde::Deserialize;

use super::journal;
use crate::{Fault, calendar::Date, json_object};

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
enum Halt {
    Freeze {},
    Hold { day: Date },
}

pub fn halted(file: &Path, today: Date) -> Result<bool, Fault> {
    let unreadable = || Fault::Input("the halt file can't be read".into());
    if let Err(e) = fs::symlink_metadata(file) {
        return match e.kind() {
            ErrorKind::NotFound => Ok(false),
            _ => Err(unreadable()),
        };
    }
    let text = journal::text(file).ok_or_else(unreadable)?;
    match json_object(&text)? {
        Halt::Freeze {} => Ok(true),
        Halt::Hold { day } if day > today => Err(Fault::Input("the hold is for a later day".into())),
        Halt::Hold { day } => Ok(day == today),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn file() -> PathBuf {
        std::env::temp_dir().join(format!("ne-crucible-halt-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn a_freeze_still_stops_the_next_day_until_the_file_is_gone() -> Result<(), Fault> {
        let path = file();
        fs::write(&path, r#"{"mode": "freeze"}"#)?;
        assert!(halted(&path, Date::parse("2026-12-29")?)?);
        let today = Date::parse("2026-12-30")?;
        assert!(halted(&path, today)?);
        fs::remove_file(&path)?;
        assert!(!halted(&path, today)?);
        Ok(())
    }

    #[test]
    fn a_hold_stops_orders_on_its_day_but_not_the_next() -> Result<(), Fault> {
        let path = file();
        fs::write(&path, r#"{"mode": "hold", "day": "2026-12-29"}"#)?;
        assert!(halted(&path, Date::parse("2026-12-29")?)?);
        assert!(!halted(&path, Date::parse("2026-12-30")?)?);
        fs::remove_file(path)?;
        Ok(())
    }

    fn refused(text: &str) -> Result<(), Fault> {
        let path = file();
        fs::write(&path, text)?;
        assert!(halted(&path, Date::parse("2026-12-30")?).is_err());
        fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn an_unknown_mode_does_not_let_orders_through() -> Result<(), Fault> {
        refused(r#"{"mode":"stop"}"#)
    }

    #[test]
    fn an_unknown_field_is_not_ignored_on_an_expired_hold() -> Result<(), Fault> {
        refused(r#"{"mode":"hold","day":"2026-12-29","until":"2026-12-31"}"#)
    }

    #[test]
    fn a_hold_without_a_valid_day_cannot_expire() -> Result<(), Fault> {
        refused(r#"{"mode":"hold"}"#)?;
        refused(r#"{"mode":"hold","day":"2026-02-30"}"#)
    }

    #[test]
    fn a_future_hold_is_not_an_expired_one() -> Result<(), Fault> {
        refused(r#"{"mode":"hold","day":"2026-12-31"}"#)
    }

    #[test]
    fn a_freeze_with_a_day_is_ambiguous() -> Result<(), Fault> {
        refused(r#"{"mode":"freeze","day":"2026-12-29"}"#)?;
        refused(r#"{"mode":"freeze","day":null}"#)
    }

    #[test]
    fn a_half_written_file_does_not_let_orders_through() -> Result<(), Fault> {
        refused(r#"{"mode":"freeze""#)
    }

    #[test]
    fn an_array_is_not_a_halt_directive() -> Result<(), Fault> {
        refused(r#"["hold","2026-12-29"]"#)?;
        refused(r#"["freeze"]"#)?;
        refused(r#"["freeze","2026-12-29"]"#)
    }

    #[test]
    fn a_folder_is_not_a_missing_file() -> Result<(), Fault> {
        let path = file();
        fs::create_dir(&path)?;
        assert!(halted(&path, Date::parse("2026-12-30")?).is_err());
        fs::remove_dir(path)?;
        Ok(())
    }

    #[test]
    fn an_unreadable_link_is_not_a_missing_file() -> Result<(), Fault> {
        let path = file();
        std::os::unix::fs::symlink(file(), &path)?;
        assert!(halted(&path, Date::parse("2026-12-30")?).is_err());
        fs::remove_file(path)?;
        Ok(())
    }
}
