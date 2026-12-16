//! Browser stand-in for the OS credential store: there is none, so tokens stay
//! in the stored config like on platforms without a keyring.

use crate::config::Account;

pub fn supported() -> bool {
    false
}

pub fn load(_accounts: &mut [Account]) {}

pub fn store(_accounts: &mut [Account]) {}
