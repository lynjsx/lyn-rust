//! The app's own setup: who is signed in comes from a cookie here.
use lyn::Setup;

pub fn setup(s: &mut Setup) -> Result<(), String> {
    s.user(|req| req.cookie("who").map(str::to_string));
    s.permissions.define("notes.read", "Read notes", "Notes", "", "setup.rs");
    let role = s.permissions.create_role("Reader", "reader", "")?;
    s.permissions.set_role_permissions(role.id, vec!["notes.read".into()])?;
    s.permissions.assign_role_to_user("ann", role.id)?;
    Ok(())
}
