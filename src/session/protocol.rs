//! What MTUI and its sign-in window say to each other.

/// Renews the session without showing anything, and stops where a person would
/// have to do something.
pub const QUIET_ARG: &str = "--quiet";
/// Printed in place of a session when only a person can sign in again.
pub const NEEDS_USER: &str = "needs-user";
