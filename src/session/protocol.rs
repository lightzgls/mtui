//! What MTUI and its sign-in window say to each other.

/// Renews the session without showing anything, and stops where a person would
/// have to do something.
// Tests open no window, and only Windows reads this in the player itself.
#[cfg_attr(all(test, not(windows)), allow(dead_code))]
pub const QUIET_ARG: &str = "--quiet";
/// Printed in place of a session when only a person can sign in again.
pub const NEEDS_USER: &str = "needs-user";
