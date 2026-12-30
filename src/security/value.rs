//! What the analysis knows about one value of a function.

use ra_ap_syntax::TextSize;

use crate::security::commands::Shell;
use crate::security::names::{Rank, is_password, is_pwd, rank};

/// A text in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    /// The text. A `format!` text keeps its placeholders.
    pub text: String,
    /// The offset of the literal.
    pub at: TextSize,
}

/// A place where data enters the function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// What the source is, for example `an environment variable`. The text
    /// never holds a value of the code, because the value can be a secret.
    pub what: String,
    /// The offset of the source.
    pub at: TextSize,
}

/// A random generator that is not a secure one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generator {
    /// The path of the generator.
    pub name: String,
    /// True when a person can always predict the output. A secure generator
    /// with a fixed seed can make test data on purpose.
    pub predictable: bool,
}

/// What the analysis knows about one value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Value {
    /// The outside source of the value.
    pub taint: Option<Origin>,
    /// The generator of the value, when it is not a secure one.
    pub weak_random: Option<Generator>,
    /// The name that says that the value is a secret.
    pub secret: Option<String>,
    /// True when the value with the name in `secret` comes from a parameter or
    /// an outside source. A value can have a fixed text with the name of a
    /// secret next to other data, and that text is no password of a person.
    pub secret_is_given: bool,
    /// The name with the word `pwd` of a value from a parameter or an outside
    /// source.
    pub pwd: Option<String>,
    /// True for a variable with no value yet, and for an empty text.
    pub unset: bool,
    /// The text of the value.
    pub text: Option<Text>,
    /// True when the value has fixed text next to an outside or unknown part.
    pub composed: bool,
    /// True when no outside part can change the meaning of the value: a
    /// literal, a number or a quoted text.
    pub fixed: bool,
    /// True when a parameter or an outside source of the function gives the
    /// value, or a part of it. A text of the program is never the password of
    /// a person.
    pub at_run_time: bool,
    /// The hash object that the value is: the index of its candidate.
    pub hasher: Option<usize>,
    /// The shell command that the value is.
    pub shell: Option<Shell>,
}

impl Value {
    /// A value that the function gets when it runs.
    pub fn given() -> Self {
        Self {
            at_run_time: true,
            ..Self::default()
        }
    }

    pub fn fixed() -> Self {
        Self {
            fixed: true,
            ..Self::default()
        }
    }

    /// The value of a variable before its first assignment.
    pub fn unset() -> Self {
        Self {
            unset: true,
            ..Self::default()
        }
    }

    /// The value of a text that is empty.
    pub fn empty(self) -> Self {
        Self {
            unset: true,
            // The value can be a structure that has an `is_empty` method.
            at_run_time: self.at_run_time,
            taint: self.taint,
            ..Self::fixed()
        }
    }

    /// True for the result of [`Self::empty`].
    pub fn is_empty(&self) -> bool {
        self.unset && self.fixed
    }

    /// How much the value looks like the password of a person.
    fn evidence(&self) -> (bool, bool, bool) {
        let name = self.secret.as_deref();
        (
            name.is_some() && self.secret_is_given,
            name.is_some_and(is_password),
            name.is_some(),
        )
    }

    /// The name of a password that a person gives, also with the word `pwd`.
    fn any_password(&self) -> Option<&str> {
        let secret = self.secret.as_deref().filter(|_| self.secret_is_given);
        secret
            .filter(|name| is_password(name))
            .or(self.pwd.as_deref())
    }

    /// The value with a part of each of the two.
    pub fn with(self, other: Self) -> Self {
        let from_other = other.evidence() > self.evidence();
        let (secret, secret_is_given) = if from_other {
            (other.secret, other.secret_is_given)
        } else {
            (self.secret, self.secret_is_given)
        };
        Self {
            taint: self.taint.or(other.taint),
            weak_random: self.weak_random.or(other.weak_random),
            secret,
            secret_is_given,
            pwd: self.pwd.or(other.pwd),
            unset: false,
            text: None,
            composed: self.composed || other.composed,
            fixed: self.fixed && other.fixed,
            at_run_time: self.at_run_time || other.at_run_time,
            hasher: None,
            shell: None,
        }
    }

    /// The value that is one of the two. A fact that makes a password hash
    /// more certain must hold on both ways.
    pub fn or(self, other: Self) -> Self {
        if self.unset {
            return other;
        }
        if other.unset {
            return self;
        }
        let pwd = match (self.any_password(), other.any_password()) {
            (Some(name), Some(_)) => Some(name.to_owned()),
            _ => None,
        };
        // One API key is enough to say that the value is not always a password.
        let secret = match (self.secret, other.secret) {
            (Some(one), Some(name)) if is_password(&one) => Some(name),
            (one, Some(_)) => one,
            (_, None) => None,
        };
        Self {
            secret,
            pwd,
            secret_is_given: self.secret_is_given && other.secret_is_given,
            unset: false,
            text: self.text.filter(|text| other.text.as_ref() == Some(text)),
            fixed: self.fixed && other.fixed,
            at_run_time: self.at_run_time && other.at_run_time,
            hasher: self.hasher.filter(|_| self.hasher == other.hasher),
            shell: self.shell.filter(|_| self.shell == other.shell),
            taint: self.taint.or(other.taint),
            weak_random: self.weak_random.or(other.weak_random),
            composed: self.composed || other.composed,
        }
    }

    /// The value after a function that can write anything into it.
    pub fn overwritten(self) -> Self {
        Self {
            taint: self.taint,
            weak_random: self.weak_random,
            composed: self.composed,
            hasher: self.hasher,
            shell: self.shell,
            ..Self::default()
        }
    }

    /// The value under a name that can say that it is a secret.
    pub fn named(mut self, name: &str) -> Self {
        if self.secret.is_none() {
            self.secret = secret_name(name);
            self.secret_is_given = self.secret.is_some() && self.at_run_time;
        }
        if self.pwd.is_none() && self.at_run_time && is_pwd(name) {
            self.pwd = Some(name.to_owned());
        }
        self
    }

    /// The value of a field that the code did not write.
    pub fn field(self, name: &str) -> Self {
        let value = Self {
            taint: self.taint,
            at_run_time: self.at_run_time,
            ..Self::default()
        };
        value.named(name)
    }

    /// The value without its text, for a step that keeps the origin only.
    pub fn without_text(self) -> Self {
        Self { text: None, ..self }
    }

    /// The name of the secret in the value, when the value can be the
    /// password of a person.
    pub fn person_secret(self) -> Option<String> {
        self.secret.filter(|_| self.secret_is_given)
    }
}

fn secret_name(name: &str) -> Option<String> {
    (rank(name) == Rank::Secret).then(|| name.to_owned())
}
