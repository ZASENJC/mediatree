//! Settings taken from the container's environment.

use super::Config;

/// The deployment's settings: starting values for the persisted fields plus the ones
/// `config.json` never holds.
#[derive(Clone)]
pub struct Environment {
    /// Defaults with the environment applied, before `config.json`.
    pub settings: Config,
    /// Legacy TMDB key; hidden from the settings page.
    pub tmdb_api_key: String,
    /// Whether `AUTH_PASS` has a value. The value itself stays with the gateway.
    pub has_auth_pass: bool,
    /// `MEDIA_ROOT`.
    pub media_root: String,
    /// `SCAN_ON_STARTUP`.
    pub scan_on_startup: bool,
    /// `ENABLE_BUILTIN_SCRAPER_PLUGINS`.
    pub enable_builtin_scraper_plugins: bool,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            settings: Config::default(),
            tmdb_api_key: String::new(),
            has_auth_pass: false,
            media_root: "/media".to_string(),
            scan_on_startup: true,
            enable_builtin_scraper_plugins: true,
        }
    }
}

impl std::fmt::Debug for Environment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Environment(..)")
    }
}

impl Environment {
    /// Reads the variables Python's settings recognise; names are case-insensitive.
    ///
    /// # Errors
    ///
    /// Names the variable whose value is not a number or a boolean.
    pub fn from_variables(
        variables: impl Iterator<Item = (String, String)>,
    ) -> Result<Self, String> {
        let mut environment = Self::default();
        for (name, value) in variables {
            environment.apply(&name.to_ascii_lowercase(), value)?;
        }
        Ok(environment)
    }

    fn apply(&mut self, name: &str, value: String) -> Result<(), String> {
        let settings = &mut self.settings;
        match name {
            "javdb_base_url" => settings.javdb_base_url = value,
            "tmdb_access_token" => settings.tmdb_access_token = value,
            "tmdb_api_key" => self.tmdb_api_key = value,
            "auth_user" => settings.auth_user = value,
            "auth_password_hash" => settings.auth_password_hash = value,
            "auth_pass" => self.has_auth_pass = !value.is_empty(),
            "media_root" => self.media_root = value,
            "scrape_concurrency_per_library" => {
                set(
                    &mut settings.scrape_concurrency_per_library,
                    name,
                    &value,
                    integer,
                )?;
            }
            "scrape_global_concurrency" => {
                set(
                    &mut settings.scrape_global_concurrency,
                    name,
                    &value,
                    integer,
                )?;
            }
            "scraper_api_concurrency" => {
                set(&mut settings.scraper_api_concurrency, name, &value, integer)?;
            }
            "update_check_interval_hours" => {
                set(
                    &mut settings.update_check_interval_hours,
                    name,
                    &value,
                    integer,
                )?;
            }
            "scraper_http_timeout" => {
                set(&mut settings.scraper_http_timeout, name, &value, float)?;
            }
            "update_check_enabled" => {
                set(&mut settings.update_check_enabled, name, &value, boolean)?;
            }
            "scan_on_startup" => set(&mut self.scan_on_startup, name, &value, boolean)?,
            "enable_builtin_scraper_plugins" => {
                set(
                    &mut self.enable_builtin_scraper_plugins,
                    name,
                    &value,
                    boolean,
                )?;
            }
            _ => {}
        }
        Ok(())
    }
}

/// An empty value counts as unset, which is what `${VAR:-}` in a compose file means.
fn set<T>(
    target: &mut T,
    name: &str,
    value: &str,
    parse: fn(&str) -> Option<T>,
) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    *target = parse(value).ok_or_else(|| {
        format!(
            "环境变量 {} 的值无效，请修正后重启",
            name.to_ascii_uppercase()
        )
    })?;
    Ok(())
}

fn integer(text: &str) -> Option<i64> {
    text.parse().ok().or_else(|| {
        let whole = text.parse::<f64>().ok()?;
        (whole.fract() == 0.0 && whole.abs() < 1e15).then_some(whole as i64)
    })
}

fn float(text: &str) -> Option<f64> {
    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

fn boolean(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "1" | "true" | "t" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "f" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}
