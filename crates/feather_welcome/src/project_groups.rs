//! The project groups of the welcome screen: names under which recent projects are listed.

use serde::{Deserialize, Serialize};

pub(crate) const STORE_KEY: &str = "feather-welcome-project-groups";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProjectGroup {
    pub name: String,
    #[serde(default)]
    pub collapsed: bool,
    /// The keys of the projects in the group.
    #[serde(default)]
    pub projects: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProjectGroups(pub Vec<ProjectGroup>);

impl ProjectGroups {
    pub fn group_of(&self, project: &str) -> Option<usize> {
        self.0
            .iter()
            .position(|group| group.projects.iter().any(|key| key == project))
    }

    /// Why `name` cannot be given to a group, other than the one at `current`.
    pub fn refusal(&self, name: &str, current: Option<usize>) -> Option<&'static str> {
        if name.is_empty() {
            Some("A project group needs a name.")
        } else if self
            .0
            .iter()
            .enumerate()
            .any(|(index, group)| Some(index) != current && group.name == name)
        {
            Some("There is a project group with this name already.")
        } else {
            None
        }
    }

    pub fn create(&mut self, name: String, project: Option<&str>) {
        self.0.push(ProjectGroup {
            name,
            collapsed: false,
            projects: Vec::new(),
        });
        if let Some(project) = project {
            self.move_to(project, Some(self.0.len() - 1));
        }
    }

    /// Puts a project into a group, or takes it out of every group.
    pub fn move_to(&mut self, project: &str, target: Option<usize>) {
        for group in &mut self.0 {
            group.projects.retain(|key| key != project);
        }
        if let Some(group) = target.and_then(|target| self.0.get_mut(target)) {
            group.collapsed = false;
            group.projects.push(project.to_string());
        }
    }

    pub fn rename(&mut self, index: usize, name: String) {
        if let Some(group) = self.0.get_mut(index) {
            group.name = name;
        }
    }

    /// Removes a group. Its projects stay in the list of recent projects.
    pub fn remove(&mut self, index: usize) {
        if index < self.0.len() {
            self.0.remove(index);
        }
    }

    pub fn toggle(&mut self, index: usize) {
        if let Some(group) = self.0.get_mut(index) {
            group.collapsed = !group.collapsed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_is_in_one_group_at_most() {
        let mut groups = ProjectGroups::default();
        groups.create("Work".into(), Some("shop"));
        groups.create("Home".into(), None);
        groups.move_to("shop", Some(1));
        assert_eq!(groups.group_of("shop"), Some(1));
        assert!(
            groups
                .0
                .first()
                .is_some_and(|group| group.projects.is_empty())
        );
        groups.move_to("shop", None);
        assert_eq!(groups.group_of("shop"), None);
    }

    #[test]
    fn a_name_is_taken_once() {
        let mut groups = ProjectGroups::default();
        groups.create("Work".into(), None);
        assert!(groups.refusal("Work", None).is_some());
        assert!(groups.refusal("", None).is_some());
        assert_eq!(groups.refusal("Work", Some(0)), None);
        groups.rename(0, "Office".into());
        assert_eq!(groups.refusal("Work", None), None);
        groups.remove(0);
        assert!(groups.0.is_empty());
    }
}
