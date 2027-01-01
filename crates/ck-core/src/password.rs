//! The optional database password's shared rules: what a password may be,
//! the generated one, and the change and status the window and the CLI
//! use for PostgreSQL ([`crate::postgresql_auth`]) and MySQL
//! ([`crate::mysql_auth`]).

use std::fmt;

use serde::Serialize;

use crate::error::{Error, Result};
use crate::service_settings::Invalid;

/// The shortest password taken.
pub const MIN_LEN: usize = 8;
/// The longest password taken.
pub const MAX_LEN: usize = 128;
/// The length of a generated password: about 143 bits.
const GENERATED_LEN: usize = 24;

/// A password that follows the rule: 8 to 128 printable ASCII characters,
/// no space. Printable ASCII is what SCRAM's SASLprep leaves unchanged, and
/// it holds no control character a client or option file could misread.
/// It never prints itself.
pub struct Password(String);

impl Password {
    pub fn new(text: String) -> std::result::Result<Self, Invalid> {
        let len = text.chars().count();
        if !(MIN_LEN..=MAX_LEN).contains(&len) {
            return Err(Invalid::new(
                "password",
                format!("it must be {MIN_LEN} to {MAX_LEN} characters long"),
            ));
        }
        if !text.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(Invalid::new(
                "password",
                "it may hold only letters, digits and printable ASCII symbols, with no spaces",
            ));
        }
        Ok(Self(text))
    }

    /// A new random password of letters and digits, which every `.env`
    /// file and connection URL takes as it is.
    pub fn generate() -> Result<Self> {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        // The largest multiple of the alphabet's size below 256: a byte at
        // or above it is skipped, so every character is equally likely.
        const LIMIT: u8 = (256 / ALPHABET.len() * ALPHABET.len()) as u8;
        let mut text = String::with_capacity(GENERATED_LEN);
        while text.len() < GENERATED_LEN {
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes)
                .map_err(|e| Error::Internal(format!("no OS randomness for a password: {e}")))?;
            for byte in bytes.into_iter().filter(|byte| *byte < LIMIT) {
                if text.len() == GENERATED_LEN {
                    break;
                }
                text.push(char::from(ALPHABET[usize::from(byte) % ALPHABET.len()]));
            }
        }
        Ok(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(..)")
    }
}

/// What a change asks for.
#[derive(Debug)]
pub enum Change {
    /// 127.0.0.1 asks for this password.
    Set(Password),
    /// 127.0.0.1 asks for none, and the account has none.
    Clear,
}

/// The password choice, as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PasswordStatus {
    /// Whether 127.0.0.1 asks for a password.
    pub password: bool,
    /// Why a password cannot be set or removed on this computer; `None`
    /// when it can.
    pub unavailable: Option<String>,
}

/// What a login on 127.0.0.1 did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Accepted,
    /// Refused for its password: none given, or a wrong one.
    Refused,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_rule_takes_printable_ascii_without_spaces() {
        let refused = |text: &str| Password::new(text.to_owned()).is_err();
        assert!(!refused("12345678"));
        assert!(!refused(&"x".repeat(MAX_LEN)));
        assert!(!refused("p@ss'w\"o;r\\d$`{}~"));
        for text in [
            "1234567",
            &"x".repeat(MAX_LEN + 1),
            "with space",
            "tab\there1",
            "line\nbreak",
            "nul\0byte1",
            "naïve-pass",
            "",
        ] {
            assert!(refused(text), "{text:?} was taken");
        }
        // The reason never quotes the password.
        let error = Password::new("secret value".to_owned()).err().unwrap();
        assert!(!error.to_string().contains("secret"), "{error}");
        assert_eq!(
            format!("{:?}", Password::new("12345678".to_owned()).unwrap()),
            "Password(..)"
        );

        let generated = Password::generate().unwrap();
        assert_eq!(generated.as_str().len(), GENERATED_LEN);
        assert!(
            generated
                .as_str()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric())
        );
        assert!(Password::new(generated.as_str().to_owned()).is_ok());
    }
}
