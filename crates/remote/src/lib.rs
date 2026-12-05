//! Remote hosts over SSH: browsing and transferring with SFTP (or shell
//! commands and `scp` where a host has no SFTP), searching with `find` on
//! the host itself, like the FISH protocol – nothing is copied to search.
//! Each host is a [`Profile`].

#![warn(missing_docs)]

pub mod profile;
mod session;
#[cfg(any(test, feature = "test-server"))]
pub mod test_server;

pub use profile::{Profile, Protocol};
pub use session::{Credentials, Entry, Error, Session, join, known_hosts_file, parent};
