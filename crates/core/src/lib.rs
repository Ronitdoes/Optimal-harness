pub mod agent;
pub mod browser;
pub mod cache;
pub mod model;
pub mod perf;
pub mod planning;
pub mod presentation;
pub mod questions;
pub mod session;
pub mod subagent;
pub mod tools;

pub fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[(byte >> 4) as usize]));
        out.push(char::from(DIGITS[(byte & 0x0f) as usize]));
    }
    out
}
