use super::*;
use crate::{ExtendSelectionDown, ExtendSelectionUp, SelectAllRows};
use pretty_assertions::assert_eq;

fn select_files(panel: &Entity<CommitPanel>, names: &[&str], cx: &mut VisualTestContext) {
    panel.update(cx, |panel, cx| {
        for (position, name) in names.iter().enumerate() {
            let index = index_of_file(panel, name);
            if position == 0 {
                panel.select(index, cx);
            } else {
                panel.toggle_selection_of(index, cx);
            }
        }
        assert_eq!(panel.selected_paths(cx).len(), names.len());
    });
}

fn shelved_names(panel: &CommitPanel) -> Vec<String> {
    panel
        .rows
        .iter()
        .filter_map(|row| match row {
            Row::ShelvedFile { path, .. } => Some(path.clone()),
            Row::ShelvedFolder { name, .. } => Some(format!("{name}/")),
            _ => None,
        })
        .collect()
}

#[gpui::test]
async fn actions_work_on_every_selected_row(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n"), ("b.txt", "one\n"), ("c.txt", "one\n")]);
    let root = directory.path();
    for name in ["a.txt", "b.txt", "c.txt", "new.txt"] {
        write(root, name, "two\n");
    }
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt", "b.txt", "c.txt", "new.txt"]
    });

    select_files(&panel, &["a.txt", "c.txt"], cx);
    panel.update_in(cx, |panel, window, cx| {
        panel.toggle_ticked(&ToggleTicked, window, cx);
        let ticks: Vec<_> = ["a.txt", "b.txt", "c.txt"]
            .into_iter()
            .map(|name| panel.tick_of(&panel.rows[index_of_file(panel, name)].clone(), cx))
            .collect();
        assert_eq!(
            ticks,
            [
                Some(ToggleState::Selected),
                Some(ToggleState::Unselected),
                Some(ToggleState::Selected)
            ]
        );
        // One of them has no tick, so both get one.
        let first = index_of_file(panel, "a.txt");
        panel.toggle_row(first, cx);
        panel.toggle_ticked(&ToggleTicked, window, cx);
        let first = panel.rows[first].clone();
        assert_eq!(panel.tick_of(&first, cx), Some(ToggleState::Selected));
        panel.toggle_ticked(&ToggleTicked, window, cx);
        assert_eq!(panel.tick_of(&first, cx), Some(ToggleState::Unselected));
    });

    // An unversioned file has no version to go back to, and stays out of the question.
    select_files(&panel, &["a.txt", "c.txt", "new.txt"], cx);
    panel.update_in(cx, |panel, window, cx| {
        panel.rollback(&Rollback, window, cx)
    });
    let (_, detail) = cx.pending_prompt().unwrap();
    assert!(detail.contains("a.txt\nc.txt"), "{detail}");
    assert!(!detail.contains("b.txt"), "{detail}");
    assert!(!detail.contains("new.txt"), "{detail}");
    cx.simulate_prompt_answer("Roll Back");
    wait_for(&panel, cx, "the rollback", |panel, _| {
        panel.busy.is_none() && file_names(panel) == ["b.txt", "new.txt"]
    });
    assert_eq!(read(root, "a.txt"), "one\n");
    assert_eq!(read(root, "b.txt"), "two\n");
    assert_eq!(read(root, "c.txt"), "one\n");
    assert_eq!(read(root, "new.txt"), "two\n");
}

#[gpui::test]
async fn a_range_of_rows_is_selected_and_kept(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n"), ("b.txt", "one\n"), ("c.txt", "one\n")]);
    let root = directory.path();
    for name in ["a.txt", "b.txt", "c.txt"] {
        write(root, name, "two\n");
    }
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel).len() == 3
    });
    panel.update_in(cx, |panel, window, cx| {
        let last = index_of_file(panel, "c.txt");
        panel.select(last, cx);
        panel.extend_selection_up(&ExtendSelectionUp, window, cx);
        let names = |panel: &CommitPanel, cx: &App| {
            panel
                .selected_files(cx)
                .iter()
                .map(|file| file.repo_path.as_unix_str().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(panel, cx), ["b.txt", "c.txt"]);

        // The rows are made anew, and the same files stay selected.
        let new = crate::messages::Grouping {
            by_folder: false,
            ..Default::default()
        };
        panel.set_grouping(new, cx);
        assert_eq!(names(panel, cx), ["b.txt", "c.txt"]);
        panel.extend_selection_up(&ExtendSelectionUp, window, cx);
        assert_eq!(names(panel, cx), ["a.txt", "b.txt", "c.txt"]);
        panel.extend_selection_down(&ExtendSelectionDown, window, cx);
        assert_eq!(names(panel, cx), ["b.txt", "c.txt"]);
        panel.select_all_rows(&SelectAllRows, window, cx);
        assert_eq!(names(panel, cx).len(), 3);
        panel.select(last, cx);
        assert_eq!(names(panel, cx), ["c.txt"]);
    });
}

#[gpui::test]
async fn several_files_move_to_another_changelist(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n"), ("b.txt", "one\n"), ("c.txt", "one\n")]);
    let root = directory.path();
    for name in ["a.txt", "b.txt", "c.txt"] {
        write(root, name, "two\n");
    }
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel).len() == 3
    });
    let created = panel.update(cx, |panel, cx| {
        panel
            .changes
            .update(cx, |changes, cx| changes.create_list("Later".into(), cx))
    });
    created.await.unwrap();
    select_files(&panel, &["a.txt", "b.txt"], cx);
    let later = panel.update(cx, |panel, cx| {
        let lists = panel.other_lists(cx);
        assert_eq!(lists.len(), 1);
        panel.move_selected(lists[0].0.clone(), cx);
        lists[0].0.clone()
    });
    wait_for(&panel, cx, "the changelists", |panel, cx| {
        panel.busy.is_none() && panel.changes.read(cx).files_in(&later).count() == 2
    });
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.notice, None);
        assert!(
            panel
                .changes
                .read(cx)
                .files_in(&later)
                .all(|file| !file.path.ends_with("c.txt"))
        );
    });
}

#[gpui::test]
async fn a_part_of_a_shelved_list_leaves_only_the_rest(cx: &mut TestAppContext) {
    init_test(cx);
    let names = ["src/a.txt", "src/b.txt", "c.txt"];
    let directory = repository_with(&names.map(|name| (name, "one\n")));
    let root = directory.path();
    for name in names {
        write(root, name, "two\n");
    }
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel).len() == 3
    });
    panel.update(cx, |panel, cx| {
        panel
            .changes
            .update(cx, |changes, cx| changes.tick_active_list(cx));
        panel.shelve_as("Work".into(), cx);
    });
    wait_for(&panel, cx, "the shelf", |panel, cx| {
        panel.busy.is_none() && panel.changes.read(cx).shelved().len() == 1
    });

    panel.update_in(cx, |panel, window, cx| {
        panel.set_tab(PanelTab::Shelf, cx);
        panel.set_open(0, true, cx);
        assert_eq!(
            shelved_names(panel),
            ["src/", "src/a.txt", "src/b.txt", "c.txt"]
        );
        // The row of a folder stands for its files.
        let folder = panel
            .rows
            .iter()
            .position(|row| matches!(row, Row::ShelvedFolder { .. }))
            .unwrap();
        panel.select(folder, cx);
        panel.unshelve_silently(&UnshelveSilently, window, cx);
    });
    wait_for(&panel, cx, "the files from the shelf", |panel, cx| {
        panel.busy.is_none() && panel.changes.read(cx).shelved().len() == 2
    });
    assert_eq!(read(root, "src/a.txt"), "two\n");
    assert_eq!(read(root, "src/b.txt"), "two\n");
    assert_eq!(read(root, "c.txt"), "one\n");
    panel.update(cx, |panel, cx| {
        assert_eq!(panel.notice, None);
        let paths = |is_unshelved: bool| {
            panel
                .changes
                .read(cx)
                .shelved()
                .iter()
                .filter(|list| list.is_unshelved == is_unshelved)
                .flat_map(|list| &list.files)
                .map(|file| file.path().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(false), ["c.txt"]);
        assert_eq!(paths(true), ["src/a.txt", "src/b.txt"]);
        assert_eq!(shelved_names(panel), ["c.txt"]);

        let grouping = crate::messages::Grouping {
            by_folder: false,
            ..Default::default()
        };
        panel.set_grouping(grouping, cx);
        assert_eq!(panel.messages.shelf_grouping(), grouping);
        assert_eq!(panel.messages.grouping(), Default::default());
    });
}

#[gpui::test]
async fn a_file_without_a_place_stays_on_the_shelf_with_its_list(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let root = directory.path();
    write(root, "new.txt", "shelved\n");
    write(root, "b.txt", "two\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel).len() == 2
    });
    for name in ["b.txt", "new.txt"] {
        tick_file(&panel, name, cx);
    }
    panel.update(cx, |panel, cx| panel.shelve_as("Work".into(), cx));
    wait_for(&panel, cx, "the shelf", |panel, cx| {
        panel.busy.is_none() && panel.changes.read(cx).shelved().len() == 1
    });
    // Another file took the name meanwhile.
    write(root, "new.txt", "other work\n");
    panel.update_in(cx, |panel, window, cx| {
        panel.set_tab(PanelTab::Shelf, cx);
        panel.set_open(0, true, cx);
        let index = panel
            .rows
            .iter()
            .position(|row| matches!(row, Row::ShelvedFile { path, .. } if path == "new.txt"))
            .unwrap();
        panel.select(index, cx);
        panel.unshelve_silently(&UnshelveSilently, window, cx);
    });
    wait_for(&panel, cx, "the refusal", |panel, _| {
        panel.busy.is_none() && panel.notice.is_some()
    });
    assert_eq!(read(root, "new.txt"), "other work\n");
    panel.read_with(cx, |panel, cx| {
        let shelved = panel.changes.read(cx).shelved();
        assert_eq!(shelved.len(), 1);
        assert_eq!(shelved[0].files.len(), 2);
        assert!(!shelved[0].is_unshelved);
    });
}
