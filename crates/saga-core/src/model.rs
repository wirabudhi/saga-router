use crate::Config;

/// One concrete upstream to try: provider id + upstream model name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTarget {
    pub provider: String,
    pub model: String,
}

/// Resolve a client model id into an ordered list of targets.
/// `combo-name` expands to its chain; `provider/model` is a single target.
pub fn resolve(config: &Config, requested: &str) -> Option<Vec<ModelTarget>> {
    if let Some(combo) = config.combos.iter().find(|c| c.name == requested) {
        return combo.models.iter().map(|m| split(config, m)).collect();
    }
    split(config, requested).map(|t| vec![t])
}

fn split(config: &Config, id: &str) -> Option<ModelTarget> {
    let (provider, model) = id.split_once('/')?;
    config.provider(provider)?;
    if model.is_empty() {
        return None;
    }
    Some(ModelTarget { provider: provider.into(), model: model.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::parse(
            "[[provider]]\nid=\"a\"\nkind=\"codebuddy-cn\"\n[[provider]]\nid=\"b\"\nkind=\"openai-compatible\"\nbase_url=\"http://x\"\n[[combo]]\nname=\"main\"\nmodels=[\"a/m1\",\"b/org/m2\"]\n",
        )
        .unwrap()
    }

    #[test]
    fn resolves_direct_and_combo() {
        let c = cfg();
        assert_eq!(resolve(&c, "a/m1").unwrap().len(), 1);
        let chain = resolve(&c, "main").unwrap();
        assert_eq!(chain[1], ModelTarget { provider: "b".into(), model: "org/m2".into() });
    }

    #[test]
    fn unknown_provider_is_none() {
        assert!(resolve(&cfg(), "zzz/m").is_none());
        assert!(resolve(&cfg(), "nomodel").is_none());
    }
}
