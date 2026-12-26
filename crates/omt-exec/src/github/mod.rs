pub mod candidate;
pub(crate) mod managed;
pub mod operator;
pub mod remote;

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}
