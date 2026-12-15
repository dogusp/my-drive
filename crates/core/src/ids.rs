//! The ids the daemon hands out: accounts, sign-ins and sign-outs.

use std::io;

/// A new id: 128 random bits from the operating system, as 32 lowercase hexadecimal digits
/// (the shape [`my_drive_ipc::types::is_id`] accepts). Never reused in practice, so a sign-in
/// queued for deletion can never be a later account's.
///
/// # Errors
///
/// When the operating system's random number generator fails.
pub(crate) fn new_id() -> io::Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_have_the_shape_the_interface_accepts_and_differ() {
        let a = new_id().unwrap();
        let b = new_id().unwrap();
        assert!(my_drive_ipc::types::is_id(&a), "{a}");
        assert_ne!(a, b);
    }
}
