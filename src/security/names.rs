//! What an identifier says about its value: whether it names a secret.

/// The lower-case words of an identifier: `userApiKey` and `USER_API_KEY`
/// both give `user`, `api` and `key`.
pub fn words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            lower = false;
            words.push(String::new());
            continue;
        }
        if (c.is_uppercase() && lower) || words.is_empty() {
            words.push(String::new());
        }
        lower = !c.is_uppercase();
        if let Some(word) = words.last_mut() {
            word.extend(c.to_lowercase());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

/// True for a word that names a password.
pub fn is_password_word(word: &str) -> bool {
    matches!(
        word,
        "password" | "passwords" | "passwd" | "pwd" | "passcode"
    )
}

/// True for the name of a password. Another secret, such as an API secret, is
/// often part of a signature that a service defines.
pub fn is_password(name: &str) -> bool {
    words(name).iter().any(|word| is_password_word(word))
}

/// True for a name such as `pwd` or `user_pwd`, and not for `pwd_len`. The word
/// is often the working directory, so it is no secret for the other rules.
pub fn is_pwd(name: &str) -> bool {
    let words = words(name);
    words.iter().any(|word| word == "pwd")
        && !words
            .iter()
            .any(|word| ABOUT_WORDS.contains(&word.as_str()))
}

/// How sure a name is that its value is a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    /// The name says nothing about a secret.
    None,
    /// The value can be a secret, for example `token` or `salt`.
    Possible,
    /// The value is a credential or a key, for example `password`.
    Secret,
}

/// One word that names a credential.
const SECRET_WORDS: [&str; 11] = [
    "password",
    "passwords",
    "passwd",
    "passphrase",
    "passcode",
    "secret",
    "secrets",
    "credential",
    "credentials",
    "csrf",
    "otp",
];
/// Two words in a row that name a credential.
const SECRET_PAIRS: [(&str, &str); 14] = [
    ("api", "key"),
    ("private", "key"),
    ("session", "key"),
    ("shared", "key"),
    ("signing", "key"),
    ("encryption", "key"),
    ("master", "key"),
    ("auth", "token"),
    ("access", "token"),
    ("session", "token"),
    ("refresh", "token"),
    ("reset", "token"),
    ("login", "token"),
    ("bearer", "token"),
];
/// Words that can name a credential, and often name something else.
const POSSIBLE_WORDS: [&str; 11] = [
    "token",
    "nonce",
    "salt",
    "key",
    "iv",
    "session",
    "cookie",
    "auth",
    "signature",
    "pin",
    "challenge",
];
/// Words that turn the name into a fact about a secret, for example
/// `password_len` or `secret_name`.
const ABOUT_WORDS: [&str; 34] = [
    "len",
    "length",
    "count",
    "size",
    "id",
    "ids",
    "name",
    "names",
    "file",
    "path",
    "dir",
    "url",
    "field",
    "prompt",
    "label",
    "policy",
    "strength",
    "type",
    "kind",
    "version",
    "index",
    "rng",
    "rand",
    "seed",
    "checksum",
    "etag",
    "cache",
    "cached",
    "fingerprint",
    "expiry",
    "ttl",
    "at",
    "error",
    "attempts",
];

/// The rank of an identifier.
pub fn rank(name: &str) -> Rank {
    let words = words(name);
    if words
        .iter()
        .any(|word| ABOUT_WORDS.contains(&word.as_str()))
    {
        return Rank::None;
    }
    let pair = words
        .windows(2)
        .any(|two| SECRET_PAIRS.contains(&(two[0].as_str(), two[1].as_str())));
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    if pair || has(&SECRET_WORDS) {
        Rank::Secret
    } else if has(&POSSIBLE_WORDS) {
        Rank::Possible
    } else {
        Rank::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_about_a_secret_is_no_secret() {
        for (name, expected) in [
            ("password", Rank::Secret),
            ("userPassword", Rank::Secret),
            ("SHARED_KEY", Rank::Secret),
            ("api_key", Rank::Secret),
            ("token", Rank::Possible),
            ("key", Rank::Possible),
            ("password_len", Rank::None),
            ("secret_name", Rank::None),
            ("monkey", Rank::None),
            ("body", Rank::None),
        ] {
            assert_eq!(rank(name), expected, "{name}");
        }
    }
}
