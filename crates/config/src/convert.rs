use crate::model::ProjectConfig;
use crate::validate::{Format, Locator, ValidationError, check, deserialize};

#[derive(Clone, Debug, PartialEq)]
pub struct Normalized {
    pub config: ProjectConfig,
    pub toml: String,
    pub converted_from: Option<Format>,
}

pub fn to_toml(config: &ProjectConfig) -> String {
    toml::to_string_pretty(config).unwrap_or_else(|err| format!("# could not render config: {err}\n"))
}

pub fn normalize(text: &str) -> Result<Normalized, Vec<ValidationError>> {
    let (config, format) = deserialize(text)?;
    let errors = check(&config, &Locator::new(text, format));
    if !errors.is_empty() {
        return Err(errors);
    }
    match format {
        Format::Toml => Ok(Normalized { config, toml: text.to_owned(), converted_from: None }),
        Format::Yaml => Ok(Normalized { toml: to_toml(&config), config, converted_from: Some(Format::Yaml) }),
    }
}
