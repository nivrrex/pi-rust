//! 审计修复：provider 专属环境变量、凭据来源顺序与 Anthropic Bearer token。
use std::collections::BTreeMap;

use pi_ai::credentials::{
    provider_api_key_env_vars, provider_auth_token_env_vars, provider_env_vars, resolve_credential,
    AuthSource, CredentialSources, EnvReader,
};

struct MapEnv(BTreeMap<String, String>);

impl EnvReader for MapEnv {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

fn env(pairs: &[(&str, &str)]) -> MapEnv {
    MapEnv(
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect(),
    )
}

#[test]
fn provider_specific_env_vars_match_upstream() {
    assert_eq!(provider_env_vars("openrouter"), vec!["OPENROUTER_API_KEY"]);
    assert_eq!(provider_env_vars("deepseek"), vec!["DEEPSEEK_API_KEY"]);
    assert_eq!(provider_env_vars("groq"), vec!["GROQ_API_KEY"]);
    assert_eq!(
        provider_env_vars("anthropic"),
        vec![
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_OAUTH_TOKEN",
            "ANTHROPIC_API_KEY"
        ]
    );
    assert_eq!(
        provider_auth_token_env_vars("anthropic"),
        vec!["ANTHROPIC_AUTH_TOKEN"]
    );
    assert_eq!(
        provider_api_key_env_vars("anthropic"),
        vec!["ANTHROPIC_OAUTH_TOKEN", "ANTHROPIC_API_KEY"]
    );
}

#[test]
fn models_json_wins_over_env_and_auth_token_wins_api_key() {
    let sources = CredentialSources {
        stored: None,
        cli_api_key: None,
        models_json_api_key: Some("models-key".to_string()),
        oauth: None,
        env_auth_token_vars: provider_auth_token_env_vars("anthropic"),
        env_api_key_vars: provider_api_key_env_vars("anthropic"),
    };
    let reader = env(&[
        ("ANTHROPIC_AUTH_TOKEN", "bearer-token"),
        ("ANTHROPIC_API_KEY", "api-key"),
    ]);
    let found = resolve_credential("anthropic", &sources, &reader).expect("可解析");
    assert_eq!(found.source, AuthSource::ModelsJson);
    assert_eq!(found.value, "models-key");

    let sources = CredentialSources {
        stored: None,
        cli_api_key: None,
        models_json_api_key: None,
        oauth: None,
        env_auth_token_vars: provider_auth_token_env_vars("anthropic"),
        env_api_key_vars: provider_api_key_env_vars("anthropic"),
    };
    let found = resolve_credential("anthropic", &sources, &reader).expect("可解析");
    assert_eq!(found.source, AuthSource::EnvAuthToken);
    assert_eq!(found.value, "bearer-token");
    assert_eq!(
        found.header_hint(),
        Some(("authorization", "Bearer bearer-token".to_string()))
    );
}
