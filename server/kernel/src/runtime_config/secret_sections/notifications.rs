//! Notices sent to people's phones.

use super::*;

/// The public ntfy server, the default until the admin names their own.
pub const DEFAULT_NTFY_SERVER: &str = "https://ntfy.sh";

// --- notification_settings ---------------------------------------------------

/// The admin's switch for notices, and the ntfy server people's topics
/// live on with its access token. Each person chooses their own topic,
/// Discord webhook and notices on their profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct NotificationSettings {
    /// Master switch: while off, nothing is sent.
    pub enabled: bool,
    /// The ntfy server, `https://ntfy.sh` unless the admin runs their own.
    pub ntfy_server: String,
    /// The ntfy access token (encrypted at rest); empty sends none.
    #[schema(value_type = String)]
    pub ntfy_token: Secret,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            ntfy_server: DEFAULT_NTFY_SERVER.to_owned(),
            ntfy_token: Secret::default(),
        }
    }
}

impl Section for NotificationSettings {
    const KEY: &'static str = "notification_settings";

    fn validate(&self) -> Result<(), ConfigError> {
        let refuse = |reason: &str| ConfigError::Validation {
            section: Self::KEY,
            field: "ntfy_server",
            reason: reason.to_owned(),
        };
        if !self.ntfy_server.starts_with("http://") && !self.ntfy_server.starts_with("https://") {
            return Err(refuse("must start with http:// or https://"));
        }
        // Every signed-in person sees the server's address on their profile;
        // the access token is the one place a credential goes.
        let host = self.ntfy_server.split_once("://").map_or("", |(_, rest)| {
            rest.split(['/', '?', '#']).next().unwrap_or("")
        });
        if host.contains('@') {
            return Err(refuse(
                "must not hold a username or password; use the access token",
            ));
        }
        Ok(())
    }

    fn normalize(&mut self) {
        normalize_http_url(&mut self.ntfy_server, "https://");
        if self.ntfy_server.is_empty() {
            DEFAULT_NTFY_SERVER.clone_into(&mut self.ntfy_server);
        }
    }
}

impl SecretSection for NotificationSettings {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            value: &mut self.ntfy_token,
            strip: true,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(server: &str) -> NotificationSettings {
        NotificationSettings {
            ntfy_server: server.to_owned(),
            ..NotificationSettings::default()
        }
    }

    #[test]
    fn the_ntfy_server_is_an_http_address_without_a_username_or_password() {
        for kept in [
            "https://ntfy.sh",
            "http://ntfy.example.test:8080/base",
            "https://ntfy.example.test/a@b",
        ] {
            assert!(at(kept).validate().is_ok(), "{kept}");
        }
        for refused in [
            "ftp://ntfy.example.test",
            "https://user:secret@ntfy.example.test",
            "https://user@ntfy.example.test/",
        ] {
            assert!(at(refused).validate().is_err(), "{refused}");
        }
    }
}
