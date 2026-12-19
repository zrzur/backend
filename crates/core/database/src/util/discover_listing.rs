//! What a server or bot needs before Discover lists it (K34): a picture
//! (server icon / bot avatar), a banner and a description.

/// The missing items, in the order the apps show them. `picture` names the
/// picture field: `icon` for a server, `avatar` for a bot.
pub fn missing(
    picture: bool,
    banner: bool,
    description: Option<&str>,
    picture_field: &'static str,
) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if !picture {
        missing.push(picture_field);
    }
    if !banner {
        missing.push("banner");
    }
    if description.is_none_or(|text| text.trim().is_empty()) {
        missing.push("description");
    }
    missing
}

/// A `FailedValidation` naming each missing item with the rule `required`,
/// or nothing when the listing is complete
#[track_caller]
pub fn require(missing: &[&'static str]) -> revolt_result::Result<()> {
    if missing.is_empty() {
        return Ok(());
    }
    Err(revolt_result::failed_validation(
        missing
            .iter()
            .map(|field| revolt_result::ValidationProblem::new(*field, "required"))
            .collect(),
    ))
}

#[cfg(test)]
mod test {
    use super::{missing, require};
    use revolt_result::ErrorType;

    #[test]
    fn a_complete_listing_misses_nothing() {
        assert!(missing(true, true, Some("A place for readers"), "icon").is_empty());
        assert!(require(&[]).is_ok());
    }

    #[test]
    fn each_missing_item_is_named() {
        assert_eq!(
            missing(false, false, None, "icon"),
            vec!["icon", "banner", "description"]
        );
        assert_eq!(missing(false, true, Some("x"), "avatar"), vec!["avatar"]);
        assert_eq!(missing(true, false, Some("x"), "icon"), vec!["banner"]);
    }

    #[test]
    fn a_blank_description_counts_as_missing() {
        assert_eq!(missing(true, true, Some("  \n "), "icon"), vec!["description"]);
        assert_eq!(missing(true, true, Some(""), "icon"), vec!["description"]);
    }

    #[test]
    fn the_error_names_every_field_as_required() {
        let error = require(&["icon", "description"]).unwrap_err();
        let ErrorType::FailedValidation { error, fields } = error.error_type else {
            panic!("wrong type");
        };
        assert_eq!(error, "icon is required; description is required");
        let named: Vec<(&str, &str)> = fields
            .iter()
            .map(|f| (f.field.as_str(), f.rule.as_str()))
            .collect();
        assert_eq!(named, vec![("icon", "required"), ("description", "required")]);
    }
}
