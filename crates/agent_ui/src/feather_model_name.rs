//! The name of the model that a session runs, for the button below the chat.

use agent_client_protocol::v2::schema as acp;

/// Longer texts are explanations and not the name of a model.
const LONGEST_NAME: usize = 40;

/// Claude Code's adapter reports the option "default" as soon as a session runs the model that the
/// default stands for, also when the user has chosen that model by its name and opens the session
/// again. The description of the option is the name of the model then.
pub(crate) fn running_model(
    option: &acp::SessionConfigOption,
    select: &acp::SessionConfigSelect,
) -> Option<String> {
    if option.category != Some(acp::SessionConfigOptionCategory::Model)
        || select.current_value.0.as_ref() != "default"
    {
        return None;
    }
    let options = match &select.options {
        acp::SessionConfigSelectOptions::Ungrouped(options) => options.iter().collect::<Vec<_>>(),
        acp::SessionConfigSelectOptions::Grouped(groups) => {
            groups.iter().flat_map(|group| &group.options).collect()
        }
        _ => return None,
    };
    let model = options
        .iter()
        .find(|option| option.value == select.current_value)?
        .description
        .as_deref()?
        .trim();
    if model.is_empty()
        || model.ends_with('.')
        || model.contains('\n')
        || model.chars().count() > LONGEST_NAME
    {
        return None;
    }
    // The same model reads the same as when it is chosen by its name.
    let mut same_model = options.iter().filter(|option| {
        option.value != select.current_value
            && option
                .name
                .strip_prefix(model)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    });
    match (same_model.next(), same_model.next()) {
        (Some(option), None) => Some(option.name.clone()),
        _ => Some(model.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_option(current: &str, description: &str, others: &[&str]) -> acp::SessionConfigOption {
        let mut options = vec![
            acp::SessionConfigSelectOption::new("default", "Default (recommended)")
                .description(description.to_owned()),
        ];
        options.extend(others.iter().enumerate().map(|(index, name)| {
            acp::SessionConfigSelectOption::new(format!("model-{index}"), (*name).to_owned())
        }));
        acp::SessionConfigOption::select("model", "Model", current.to_owned(), options)
            .category(acp::SessionConfigOptionCategory::Model)
    }

    fn shown(option: &acp::SessionConfigOption) -> Option<String> {
        let acp::SessionConfigKind::Select(select) = &option.kind else {
            panic!("a model is chosen from a list");
        };
        running_model(option, select)
    }

    #[test]
    fn the_default_model_is_shown_by_its_name() {
        let big = "Big · big-model-5[1m]";
        assert_eq!(
            shown(&model_option("default", "Big", &[big, "Small 2"])).as_deref(),
            Some(big)
        );
        assert_eq!(
            shown(&model_option("default", "Big", &["Big 4", "Big 5"])).as_deref(),
            Some("Big")
        );
        assert_eq!(
            shown(&model_option("default", "big-model-5", &["Small 2"])).as_deref(),
            Some("big-model-5")
        );
    }

    #[test]
    fn a_chosen_model_and_an_explanation_keep_the_name_of_the_option() {
        assert_eq!(shown(&model_option("model-0", "Big", &["Small 2"])), None);
        assert_eq!(
            shown(&model_option("default", "Uses what fits the task.", &[])),
            None
        );
        assert_eq!(shown(&model_option("default", "", &[])), None);
        let mut without_category = model_option("default", "Big", &[]);
        without_category.category = None;
        assert_eq!(shown(&without_category), None);
    }
}
