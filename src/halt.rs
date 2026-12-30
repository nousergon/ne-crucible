//! Whether somebody stopped all orders for a day, from the operator's halt file.

use std::{fs, io::ErrorKind, path::Path};

use crate::{Fault, calendar::Date};

/// The dates written in `text`, if it holds any in the calendar's `YYYY-MM-DD` form.
fn dates(text: &str) -> Vec<Date> {
    text.split(|c: char| !c.is_ascii_digit() && c != '-')
        .filter(|part| part.len() == 10)
        .filter_map(|part| Date::parse(part).ok())
        .collect()
}

/// True if the halt file stops trading on `day`. A missing file stops nothing. An existing file that says another day
/// stops nothing either, and one that can't be read is a fault.
pub fn halted(day: Date, halt: &Path) -> Result<bool, Fault> {
    let unread = || Fault::Input("the halt file can't be read".into());
    let kind = match fs::symlink_metadata(halt) {
        Ok(of) => of.file_type(),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(unread()),
    };
    if kind.is_dir() {
        return match fs::symlink_metadata(halt.join(day.to_string())) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(_) => Err(unread()),
        };
    }
    if !kind.is_file() {
        return Err(unread());
    }
    let text = fs::read_to_string(halt).map_err(|_| unread())?;
    let text = text.trim();
    if text.is_empty() {
        return Ok(true);
    }
    let lower = text.to_ascii_lowercase();
    if matches!(lower.as_str(), "false" | "0" | "no" | "off") {
        return Ok(false);
    }
    if matches!(lower.as_str(), "true" | "1" | "yes" | "on") {
        return Ok(true);
    }
    let written = dates(text);
    if !written.is_empty() {
        return Ok(written.contains(&day));
    }
    // Any other text in the file is the operator's mark that trading is stopped.
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_unreadable_halt_file_stops_nothing_or_is_a_fault() -> Result<(), Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-halt-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&folder)?;
        let day = Date::parse("2026-12-30")?;
        let missing = folder.join("halt");
        assert!(!halted(day, &missing)?);
        fs::write(&missing, [0xff])?;
        assert!(halted(day, &missing).is_err());
        fs::write(&missing, "2026-12-29")?;
        assert!(!halted(day, &missing)?);
        fs::write(&missing, "2026-12-30")?;
        assert!(halted(day, &missing)?);
        fs::remove_dir_all(&folder)?;
        Ok(())
    }
}
