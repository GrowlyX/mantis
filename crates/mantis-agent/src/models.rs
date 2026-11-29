//! What the agent can run on: each provider, whether it is ready here, and its models.
//!
//! Claude Code, Codex and Muse Code are agents the person has installed and signed in to;
//! Mantis drives them and serves its board tools to them over MCP, so the plan they pay for
//! is the one used. The Anthropic API is the fallback that needs only a key. Claude's models
//! are known ahead; Codex and Muse say what they offer when asked, which takes a moment, so
//! [`catalog`] is meant to be called off the interface thread.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    ClaudeCode,
    Codex,
    Muse,
    AnthropicApi,
}

impl Provider {
    /// In the order the picker lists them.
    pub const ALL: [Provider; 4] = [Provider::ClaudeCode, Provider::Codex, Provider::Muse, Provider::AnthropicApi];

    /// How it is written in settings.
    pub fn id(self) -> &'static str {
        match self {
            Provider::ClaudeCode => "claude-code",
            Provider::Codex => "codex",
            Provider::Muse => "muse",
            Provider::AnthropicApi => "api",
        }
    }

    pub fn from_id(id: &str) -> Option<Provider> {
        match id.trim().to_lowercase().as_str() {
            "claude-code" | "claude" | "cc" | "claude code" => Some(Provider::ClaudeCode),
            "codex" | "openai" => Some(Provider::Codex),
            "muse" | "muse-code" | "muse code" | "meta" => Some(Provider::Muse),
            "api" | "anthropic" | "anthropic-api" => Some(Provider::AnthropicApi),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Provider::ClaudeCode => "Claude Code",
            Provider::Codex => "Codex",
            Provider::Muse => "Muse Code",
            Provider::AnthropicApi => "Anthropic API",
        }
    }

    /// The icon asset with the provider's mark.
    pub fn icon(self) -> &'static str {
        match self {
            Provider::ClaudeCode => "provider-claude",
            Provider::AnthropicApi => "provider-anthropic",
            Provider::Codex => "provider-openai",
            Provider::Muse => "provider-muse",
        }
    }

    /// The mark's own colour, or none for one drawn in the text colour.
    pub fn color(self) -> Option<u32> {
        match self {
            Provider::ClaudeCode => Some(0xd97757),
            Provider::AnthropicApi => None,
            Provider::Codex => None,
            Provider::Muse => Some(0x0081fb),
        }
    }

    /// The program it runs as, when it is one and is installed.
    pub fn program(self) -> Option<PathBuf> {
        match self {
            Provider::ClaudeCode => crate::harness::find_claude(),
            Provider::Codex => find_program("codex", "MANTIS_CODEX", "codex_path"),
            Provider::Muse => find_program("muse", "MANTIS_MUSE", "muse_path"),
            Provider::AnthropicApi => None,
        }
    }
}

/// A program by name: from an environment variable or a config key when set, else from
/// the search path or where installers put it. An app started from the Finder has a short
/// search path, so the usual places are tried by name.
pub fn find_program(name: &str, env: &str, key: &str) -> Option<PathBuf> {
    if let Some(path) = crate::config_value(env, key) {
        let path = PathBuf::from(path);
        return crate::harness::runnable(&path).then_some(path);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut places: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(home) = &home {
        places.extend([home.join(".local/bin"), home.join(".npm-global/bin"), home.join(".bun/bin"), home.join(".cargo/bin")]);
    }
    places.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    places.into_iter().map(|dir| dir.join(name)).find(|p| crate::harness::runnable(p))
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelInfo {
    /// What the provider calls it.
    pub id: String,
    /// What the picker shows.
    pub name: String,
    /// The reasoning efforts it takes, lowest first, as the provider names them. Empty when
    /// it takes none.
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
    /// The provider's own default.
    pub default: bool,
}

impl ModelInfo {
    pub fn new(id: &str, name: &str, efforts: &[&str], default_effort: Option<&str>) -> ModelInfo {
        ModelInfo { id: id.into(), name: name.into(), efforts: efforts.iter().map(|e| e.to_string()).collect(), default_effort: default_effort.map(String::from), default: false }
    }

    /// The effort to use: `wanted` when the model takes it, else the nearest it does, else
    /// its default.
    pub fn effort_for(&self, wanted: &str) -> Option<String> {
        if self.efforts.is_empty() {
            return None;
        }
        if self.efforts.iter().any(|e| e == wanted) {
            return Some(wanted.to_string());
        }
        let rank = |e: &str| EFFORT_ORDER.iter().position(|x| *x == e);
        match rank(wanted) {
            Some(w) => self.efforts.iter().min_by_key(|e| rank(e).map_or(usize::MAX, |r| r.abs_diff(w))).cloned(),
            None => self.default_effort.clone().or_else(|| self.efforts.last().cloned()),
        }
    }
}

/// Every effort any provider names, lowest first.
pub const EFFORT_ORDER: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

/// An effort as the picker shows it.
pub fn effort_label(effort: &str) -> String {
    match effort {
        "xhigh" => "Extra high".into(),
        "max" => "Max".into(),
        "none" => "None".into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

/// Claude's models, which Claude Code and the API both take.
pub fn claude_models() -> Vec<ModelInfo> {
    let all = ["low", "medium", "high", "xhigh", "max"];
    let mut models = vec![
        ModelInfo::new("claude-opus-5-5", "Opus 5.5", &all, Some("high")),
        ModelInfo::new("claude-fable-5-2", "Fable 5.2", &all, Some("high")),
        ModelInfo::new("claude-sonnet-5-5", "Sonnet 5.5", &all, Some("high")),
        ModelInfo::new("claude-haiku-5-5", "Haiku 5.5", &["low", "medium", "high"], Some("medium")),
    ];
    models[0].default = true;
    models
}

/// A provider as the picker sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderStatus {
    pub provider: Provider,
    /// It can run a turn now.
    pub ready: bool,
    /// Why it cannot, or what to know about it: "Not installed", "Not signed in".
    pub note: Option<String>,
    pub models: Vec<ModelInfo>,
}

impl ProviderStatus {
    pub fn model(&self, id: &str) -> Option<&ModelInfo> {
        self.models.iter().find(|m| m.id == id)
    }
}

/// Every provider, whether it is ready, and what models it offers. Asks the installed
/// agents, so it takes a few seconds: call it off the interface thread.
pub fn catalog() -> Vec<ProviderStatus> {
    let handles: Vec<_> = Provider::ALL.into_iter().map(|p| std::thread::spawn(move || status(p))).collect();
    handles.into_iter().zip(Provider::ALL).map(|(h, p)| h.join().unwrap_or_else(|_| ProviderStatus { provider: p, ready: false, note: Some("Could not be asked".into()), models: vec![] })).collect()
}

/// What can be known without asking anything: Claude's models, and whether the programs exist.
pub fn quick_catalog() -> Vec<ProviderStatus> {
    Provider::ALL
        .into_iter()
        .map(|p| match p {
            Provider::AnthropicApi => api_status(),
            Provider::ClaudeCode => ProviderStatus { provider: p, ready: p.program().is_some(), note: p.program().is_none().then(|| "Not installed".into()), models: claude_models() },
            _ => ProviderStatus { provider: p, ready: false, note: Some(if p.program().is_some() { "Checking…" } else { "Not installed" }.into()), models: vec![] },
        })
        .collect()
}

fn api_status() -> ProviderStatus {
    let key = crate::anthropic_key().is_some();
    ProviderStatus { provider: Provider::AnthropicApi, ready: key, note: (!key).then(|| "No API key".into()), models: claude_models() }
}

fn status(provider: Provider) -> ProviderStatus {
    let missing = || ProviderStatus { provider, ready: false, note: Some("Not installed".into()), models: vec![] };
    match provider {
        Provider::AnthropicApi => api_status(),
        Provider::ClaudeCode => match provider.program() {
            Some(_) => ProviderStatus { provider, ready: true, note: None, models: claude_models() },
            None => missing(),
        },
        Provider::Codex => match provider.program() {
            Some(program) => match crate::codex::models(&program) {
                Ok(models) => ProviderStatus { provider, ready: !models.is_empty(), note: models.is_empty().then(|| "No models offered".into()), models },
                Err(e) => ProviderStatus { provider, ready: false, note: Some(short(&e)), models: vec![] },
            },
            None => missing(),
        },
        Provider::Muse => match provider.program() {
            Some(program) => match crate::muse::models(&program) {
                Ok(models) => ProviderStatus { provider, ready: !models.is_empty(), note: models.is_empty().then(|| "No models offered".into()), models },
                Err(e) => ProviderStatus { provider, ready: false, note: Some(short(&e)), models: vec![] },
            },
            None => missing(),
        },
    }
}

fn short(e: &anyhow::Error) -> String {
    let text = format!("{e:#}");
    let lower = text.to_lowercase();
    if lower.contains("login") || lower.contains("logged in") || lower.contains("sign in") || lower.contains("auth") {
        "Not signed in".into()
    } else {
        text.chars().take(80).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_effort_the_model_lacks_becomes_the_nearest_it_has() {
        let haiku = &claude_models()[3];
        assert_eq!(haiku.effort_for("high").as_deref(), Some("high"));
        assert_eq!(haiku.effort_for("max").as_deref(), Some("high"));
        assert_eq!(haiku.effort_for("minimal").as_deref(), Some("low"));
        assert_eq!(ModelInfo::new("x", "X", &[], None).effort_for("high"), None);
        assert_eq!(effort_label("xhigh"), "Extra high");
        assert_eq!(effort_label("medium"), "Medium");
        for p in Provider::ALL {
            assert_eq!(Provider::from_id(p.id()), Some(p));
        }
    }
}
