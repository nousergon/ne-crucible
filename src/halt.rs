//! Whether somebody stopped all orders for a day, from the operator's halt file.

use std::{fs, io::ErrorKind, path::Path};

use crate::{Fault, calendar::Date};

/// True if the halt file lists `day`. A missing file stops nothing. A file that can't be read, or that holds anything
/// but dates, is a fault.
pub fn halted(day: Date, halt: &Path) -> Result<bool, Fault> {
    let text = match fs::read_to_string(halt) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(Fault::Input("the halt file can't be read".into())),
    };
    let mut halted = false;
    for part in text.split_whitespace() {
        let date =
            Date::parse(part).map_err(|_| Fault::Input("the halt file holds something that isn't a date".into()))?;
        halted |= date == day;
    }
    Ok(halted)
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

    #[test]
    fn a_partial_date_in_the_halt_file_is_not_read_as_no_halt() -> Result<(), Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-halt-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&folder)?;
        let halt = folder.join("halt");
        fs::write(&halt, "2026-12-29\n2026-12-3")?;
        assert!(halted(Date::parse("2026-12-30")?, &halt).is_err());
        fs::remove_dir_all(&folder)?;
        Ok(())
    }
}
