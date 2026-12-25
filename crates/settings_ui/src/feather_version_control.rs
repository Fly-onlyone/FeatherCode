//! Feather: the parts of the page Version Control that the original editor does not have.

use crate::{SettingField, SettingItem, SettingsPageItem, USER};

pub(crate) fn sections() -> [SettingsPageItem; 5] {
    [
        SettingsPageItem::SectionHeader("Confirmation"),
        SettingsPageItem::SettingItem(SettingItem {
            title: "When Files Are Created",
            description: "What happens with a file that you make in Feather, in a Git repository.",
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some("git.when_files_are_created"),
                pick: |content| content.git.as_ref()?.when_files_are_created.as_ref(),
                write: |content, value, _| {
                    content.git.get_or_insert_default().when_files_are_created = value;
                },
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "When Files Are Deleted",
            description: "What happens with a file that you delete in Feather and that Git has.",
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some("git.when_files_are_deleted"),
                pick: |content| content.git.as_ref()?.when_files_are_deleted.as_ref(),
                write: |content, value, _| {
                    content.git.get_or_insert_default().when_files_are_deleted = value;
                },
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SectionHeader("Push"),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Protected Branches",
            description: "A forced push never overwrites these. Commas between names; * stands for any text, as in release/*.",
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some("git.protected_branches"),
                pick: |content| content.git.as_ref()?.protected_branches.as_ref(),
                write: |content, value, _| {
                    content.git.get_or_insert_default().protected_branches = value;
                },
            }),
            metadata: None,
            files: USER,
        }),
    ]
}
