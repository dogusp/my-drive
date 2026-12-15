//! The process protections, in a test binary of their own: they change the whole process, so
//! no other test shares it.

use rustix::process::{DumpableBehavior, dumpable_behavior};

#[test]
fn core_dumps_are_turned_off() {
    my_drived::hardening::disable_core_dumps().unwrap();
    assert_eq!(dumpable_behavior().unwrap(), DumpableBehavior::NotDumpable);
}
