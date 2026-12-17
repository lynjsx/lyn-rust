//! Users come from a cookie here.
use lyn::Setup;

pub fn setup(s: &mut Setup) -> Result<(), String> {
    s.user(|req| req.cookie("who").map(str::to_string));
    Ok(())
}
