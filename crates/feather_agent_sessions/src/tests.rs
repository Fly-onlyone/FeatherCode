use std::path::Path;

use agent_client_protocol::v2::schema as acp;
use agent_ui::{
    AgentPanel, ClosedWindowsGoOn, CostSource, SessionConversation, SessionExtras, SessionGroupId,
    SessionStore, StoredCost, TerminalId, ThreadId, ThreadWork,
    terminal_thread_metadata_store::{TerminalThreadMetadata, TerminalThreadMetadataStore},
    thread_metadata_store::{ThreadMetadata, ThreadMetadataStore},
};
use chrono::{DateTime, TimeDelta, Utc};
use collections::{HashMap, HashSet};
use feather_schedules::ScheduledJob;
use feather_terminal_agents::ReportedState;
use fs::{FakeFs, Fs};
use gpui::{
    AppContext as _, Entity, Focusable as _, Modifiers, SharedString, TestAppContext,
    VisualTestContext, px,
};
use project::{AgentId, Project as FolderProject, WorktreePaths};
use serde_json::json;
use settings::KeymapFile;
use util::{path, path_list::PathList};
use workspace::{MultiWorkspace, Workspace};
use zed_actions::feather_agent_sessions::{ToggleArchived, TogglePinned};

use crate::{
    AgentSessionsPanel,
    commands::delete_detail,
    model::{
        Elsewhere, Grouping, MORE_ROWS, Project, ProjectKey, Row, RowId, Scope, Section, Session,
        Status, View, ViewOptions, age, build_rows, cost_text, counters,
    },
    session_list::REFRESH_DELAY,
    session_panel::fitting_counters,
};

fn key(folder: &str) -> ProjectKey {
    ProjectKey::new(PathList::new(&[Path::new(folder)]), None)
}

fn at(minutes: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + minutes * 60, 0).unwrap()
}

fn session(folder: &str, title: &str, minutes: i64) -> Session {
    Session {
        conversation: SessionConversation::Thread(ThreadId::new()),
        project: key(folder),
        folders: key(folder).folders,
        remote: None,
        title: title.to_string().into(),
        agent: "claude-acp".into(),
        external_id: None,
        time: at(minutes),
        archived: false,
        work: ThreadWork::Idle,
        extras: SessionExtras::default(),
        elsewhere: Elsewhere::default(),
    }
}

fn project(folder: &str, listed: bool, opened: i64) -> Project {
    Project {
        key: key(folder),
        remote: None,
        last_opened: Some(at(opened)),
        listed,
    }
}

#[derive(Default)]
struct Looked {
    options: ViewOptions,
    query: &'static str,
    status: Option<Status>,
    collapsed: HashSet<Section>,
    more: HashMap<ProjectKey, usize>,
    current: Option<ProjectKey>,
    shown: Option<SessionConversation>,
}

impl Looked {
    fn rows(
        &self,
        sessions: &[Session],
        projects: &[Project],
        groups: &[(SessionGroupId, SharedString)],
    ) -> Vec<String> {
        let view = View {
            options: self.options,
            query: self.query,
            status: self.status,
            collapsed: &self.collapsed,
            more: &self.more,
            current: self.current.as_ref(),
            shown: self.shown,
        };
        build_rows(sessions, projects, groups, &view)
            .iter()
            .map(|row| match row {
                Row::Section(Section::Pinned) => "[Pinned]".to_string(),
                Row::Section(Section::Group(group)) => {
                    let name = groups.iter().find(|(id, _)| id == group).unwrap();
                    format!("[{}]", name.1)
                }
                Row::Section(Section::Project(project)) => format!("# {}", project.name()),
                Row::Section(Section::State(status)) => format!("[{}]", status.label()),
                Row::Session {
                    conversation,
                    with_project,
                } => {
                    let session = sessions
                        .iter()
                        .find(|session| session.conversation == *conversation)
                        .unwrap();
                    if *with_project {
                        format!("{} @ {}", session.title, session.project.name())
                    } else {
                        session.title.to_string()
                    }
                }
                Row::ShowMore { hidden, .. } => format!("more {hidden}"),
            })
            .collect()
    }
}

#[test]
fn projects_are_ordered_by_this_window_then_by_activity() {
    let sessions = [
        session("/beta", "Old", 1),
        session("/gamma", "Fresh", 20),
        session("/beta", "Newer", 10),
    ];
    let projects = [
        project("/opened-long-ago", true, 2),
        project("/opened-lately", true, 30),
        project("/beta", true, 0),
        project("/unlisted", false, 40),
    ];
    let looked = Looked {
        current: Some(key("/alpha")),
        ..Default::default()
    };

    assert_eq!(
        looked.rows(&sessions, &projects, &[]),
        [
            "# alpha",
            "# gamma",
            "Fresh",
            "# beta",
            "Newer",
            "Old",
            "# opened-lately",
            "# opened-long-ago",
        ]
    );
}

#[test]
fn pinned_sessions_and_groups_come_first() {
    let group = SessionGroupId(1);
    let empty = SessionGroupId(2);
    let groups = [
        (group, SharedString::from("Review")),
        (empty, SharedString::from("Later")),
    ];
    let mut pinned_second = session("/alpha", "Pinned later", 30);
    pinned_second.extras.pinned_at = Some(at(5));
    let mut pinned_first = session("/beta", "Pinned first", 1);
    pinned_first.extras.pinned_at = Some(at(2));
    let mut grouped = session("/alpha", "Grouped", 2);
    grouped.extras.group = Some(group);
    let sessions = [
        pinned_second,
        grouped,
        session("/alpha", "Plain", 3),
        pinned_first,
    ];
    let looked = Looked::default();

    assert_eq!(
        looked.rows(&sessions, &[], &groups),
        [
            "[Pinned]",
            "Pinned first @ beta",
            "Pinned later @ alpha",
            "[Review]",
            "Grouped @ alpha",
            "[Later]",
            "# alpha",
            "Plain",
            // Its only session is pinned.
            "# beta",
        ]
    );
}

#[test]
fn a_narrow_header_drops_zero_counts_first_and_cuts_no_number() {
    let shown = |room: f32, zeros: [bool; 3]| {
        let counters = zeros.map(|is_zero| (px(30.), is_zero));
        fitting_counters(px(room), px(100.), px(4.), px(5.), counters)
    };
    let zeros = [true, false, true];
    // The name, the gap and three counters take 204.
    assert_eq!(shown(204., zeros), [true, true, true]);
    assert_eq!(shown(203., zeros), [true, true, false]);
    assert_eq!(shown(168., zeros), [false, true, false]);
    // The name gets shorter now, and the number stays.
    assert_eq!(shown(40., zeros), [false, true, false]);
    assert_eq!(shown(29., zeros), [false, false, false]);
    // Numbers that count something stay while they fit whole.
    assert_eq!(shown(120., [false; 3]), [true, true, true]);
    assert_eq!(shown(99., [false; 3]), [true, true, false]);
}

#[test]
fn counters_and_their_filters_follow_what_the_agents_do() {
    let mut waiting = session("/alpha", "Waiting", 1);
    waiting.work = ThreadWork::WaitingForAnswer;
    let mut working = session("/alpha", "Working", 2);
    working.work = ThreadWork::Working;
    let mut done = session("/beta", "Done", 3);
    done.extras.unread = true;
    let mut archived = session("/beta", "Archived", 4);
    archived.extras.unread = true;
    archived.archived = true;
    let sessions = [
        waiting,
        working,
        done,
        archived,
        session("/beta", "Read", 5),
    ];

    let counted = counters(&sessions);
    assert_eq!(
        (counted.needs_input, counted.working, counted.done),
        (1, 1, 1)
    );

    let looked = Looked {
        status: Some(Status::Done),
        current: Some(key("/alpha")),
        ..Default::default()
    };
    assert_eq!(looked.rows(&sessions, &[], &[]), ["# beta", "Done"]);

    let by_state = Looked {
        options: ViewOptions {
            grouping: Grouping::State,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        by_state.rows(&sessions, &[], &[]),
        [
            "[Needs Input]",
            "Waiting @ alpha",
            "[Working]",
            "Working @ alpha",
            "[Done, Not Read]",
            "Done @ beta",
            "[Earlier]",
            "Read @ beta",
        ]
    );
}

#[test]
fn a_search_matches_titles_and_project_names() {
    let sessions = [
        session("/alpha", "Fix the parser", 1),
        session("/parser-tools", "Write docs", 2),
        session("/beta", "Other", 3),
    ];
    let projects = [project("/parser-empty", true, 0)];
    let mut looked = Looked {
        query: "PARSER",
        current: Some(key("/beta")),
        ..Default::default()
    };
    // What a search finds shows even in a closed project.
    looked
        .collapsed
        .insert(Section::Project(key("/parser-tools")));

    assert_eq!(
        looked.rows(&sessions, &projects, &[]),
        [
            "# parser-tools",
            "Write docs",
            "# alpha",
            "Fix the parser",
            "# parser-empty",
        ]
    );
}

#[test]
fn a_project_shows_five_rows_and_then_more() {
    let sessions = (0..8)
        .map(|number| session("/alpha", &format!("Session {number}"), 100 - number))
        .collect::<Vec<_>>();
    let mut looked = Looked::default();

    let rows = looked.rows(&sessions, &[], &[]);
    assert_eq!(rows.len(), 7);
    assert_eq!(rows.last().map(String::as_str), Some("more 3"));

    // The session whose tab is shown is not left out.
    looked.shown = Some(sessions[7].conversation);
    let rows = looked.rows(&sessions, &[], &[]);
    assert_eq!(&rows[6..], ["Session 7", "more 2"]);

    looked.more.insert(key("/alpha"), MORE_ROWS);
    assert_eq!(looked.rows(&sessions, &[], &[]).len(), 9);
}

#[test]
fn archived_sessions_show_only_when_asked_for() {
    let mut archived = session("/alpha", "Put away", 1);
    archived.archived = true;
    let sessions = [archived, session("/beta", "Active", 2)];
    let mut looked = Looked {
        current: Some(key("/beta")),
        ..Default::default()
    };
    assert_eq!(looked.rows(&sessions, &[], &[]), ["# beta", "Active"]);

    looked.options.scope = Scope::Archived;
    assert_eq!(looked.rows(&sessions, &[], &[]), ["# alpha", "Put away"]);

    looked.options.scope = Scope::All;
    assert_eq!(
        looked.rows(&sessions, &[], &[]),
        ["# beta", "Active", "# alpha", "Put away"]
    );
}

#[test]
fn ages_are_short() {
    let now = at(0);
    let ago = |delta: TimeDelta| age(now - delta, now);
    assert_eq!(ago(TimeDelta::seconds(59)), "now");
    assert_eq!(ago(TimeDelta::minutes(5)), "5m");
    assert_eq!(ago(TimeDelta::hours(3)), "3h");
    assert_eq!(ago(TimeDelta::days(2)), "2d");
    assert_eq!(ago(TimeDelta::days(22)), "3w");
    // A clock that was set back.
    assert_eq!(ago(TimeDelta::minutes(-5)), "now");
}

#[test]
fn costs_are_shown_as_reported_and_are_not_added() {
    let cost = |amount: f64, currency: &'static str, source| {
        StoredCost::from_amount(amount, currency.into(), source).unwrap()
    };
    assert_eq!(cost_text(&[]), None);
    assert_eq!(
        cost_text(&[cost(1.234, "USD", CostSource::Provider)]).as_deref(),
        Some("$1.23")
    );
    assert_eq!(
        cost_text(&[cost(1415.475, "USD", CostSource::Agent)]).as_deref(),
        Some("~$1415.48")
    );
    assert_eq!(
        cost_text(&[
            cost(2., "CNY", CostSource::Agent),
            cost(0.001, "USD", CostSource::Provider),
        ])
        .as_deref(),
        Some("<$0.01 · ~2.00 CNY")
    );
}

struct Opened {
    panel: Entity<AgentSessionsPanel>,
    multi_workspace: Entity<MultiWorkspace>,
    workspace: Entity<Workspace>,
}

async fn open_window(cx: &mut TestAppContext) -> (Opened, &mut VisualTestContext) {
    agent_ui::test_support::init_test(cx);
    cx.update(|cx| {
        ThreadMetadataStore::init_global(cx);
        SessionStore::init_global(cx);
        crate::init(cx);
        // The keys of the program, in the order in which it loads them.
        for asset_path in [
            settings::DEFAULT_KEYMAP_PATH,
            "keymaps/feather/tool_windows.json",
        ] {
            let bindings = KeymapFile::load_asset_allow_partial_failure(asset_path, cx).unwrap();
            cx.bind_keys(bindings);
        }
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/alpha"),
        json!({ ".git": { "HEAD": "ref: refs/heads/main\n" } }),
    )
    .await;
    cx.update(|cx| <dyn Fs>::set_global(fs.clone(), cx));
    let project = FolderProject::test(fs, [Path::new(path!("/alpha"))], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = AgentSessionsPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        workspace.focus_panel::<AgentSessionsPanel>(window, cx);
        panel
    });
    cx.run_until_parked();
    let window = Opened {
        panel,
        multi_workspace,
        workspace,
    };
    (window, cx)
}

fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(REFRESH_DELAY * 2);
    cx.run_until_parked();
}

fn save_thread(
    title: &str,
    folder: &str,
    minutes_ago: i64,
    cx: &mut VisualTestContext,
) -> ThreadId {
    let thread_id = ThreadId::new();
    let folders = PathList::new(&[Path::new(folder)]);
    let metadata = ThreadMetadata {
        thread_id,
        session_id: Some(acp::SessionId::new(title.to_string())),
        agent_id: AgentId::new("claude-acp"),
        title: Some(title.to_string().into()),
        title_override: None,
        updated_at: Utc::now() - TimeDelta::minutes(minutes_ago),
        created_at: None,
        interacted_at: None,
        worktree_paths: WorktreePaths::from_folder_paths(&folders),
        remote_connection: None,
        archived: false,
    };
    cx.update(|_, cx| {
        ThreadMetadataStore::global(cx).update(cx, |store, cx| store.save(metadata, cx));
    });
    thread_id
}

#[gpui::test]
async fn a_terminal_session_has_the_age_of_its_last_activity(cx: &mut TestAppContext) {
    let (window, cx) = open_window(cx).await;
    let terminal_id = TerminalId::test_new();
    let conversation = SessionConversation::Terminal(terminal_id);
    let created_at = Utc::now() - TimeDelta::minutes(60);
    let folders = PathList::new(&[Path::new(path!("/alpha"))]);
    cx.update(|_, cx| {
        TerminalThreadMetadataStore::global(cx).update(cx, |store, cx| {
            let metadata = TerminalThreadMetadata {
                terminal_id,
                title: "Fix it".into(),
                custom_title: None,
                created_at,
                worktree_paths: WorktreePaths::from_folder_paths(&folders),
                remote_connection: None,
                working_directory: None,
                agent: None,
            };
            store.save(metadata, cx);
        });
    });
    settle(cx);
    let time = |cx: &mut VisualTestContext| {
        window.panel.read_with(cx, |panel, cx| {
            let list = panel.list.read(cx);
            list.session(conversation).map(|session| session.time)
        })
    };
    assert_eq!(time(cx), Some(created_at));

    let active_at = created_at + TimeDelta::minutes(59);
    cx.update(|_, cx| {
        SessionStore::global(cx).update(cx, |store, cx| {
            store.update_extras(
                conversation,
                |extras| extras.active_at = Some(active_at),
                cx,
            );
        });
    });
    settle(cx);
    assert_eq!(time(cx), Some(active_at));
}

fn row_count(window: &Opened, cx: &mut VisualTestContext) -> usize {
    window.panel.read_with(cx, |panel, _| panel.rows.len())
}

fn selected(window: &Opened, cx: &mut VisualTestContext) -> Option<RowId> {
    window
        .panel
        .read_with(cx, |panel, _| panel.selected.clone())
}

fn session_row(thread_id: ThreadId) -> Option<RowId> {
    Some(RowId::Session(SessionConversation::Thread(thread_id)))
}

#[gpui::test]
async fn init_turns_the_tabs_of_sessions_on(cx: &mut TestAppContext) {
    let (_window, cx) = open_window(cx).await;
    cx.update(|_, cx| assert!(workspace::session_tabs_enabled(cx)));
}

#[gpui::test]
async fn the_list_is_used_with_the_keyboard(cx: &mut TestAppContext) {
    let (window, cx) = open_window(cx).await;
    let older = save_thread("Older", path!("/alpha"), 30, cx);
    let newest = save_thread("Newest", path!("/alpha"), 1, cx);
    settle(cx);
    assert_eq!(row_count(&window, cx), 3);
    window.panel.read_with(cx, |panel, cx| {
        let facts = panel.list.read(cx).facts(&key(path!("/alpha")));
        assert_eq!(
            facts.and_then(|facts| facts.branch.clone()),
            Some("main".into())
        );
    });

    cx.simulate_keystrokes("down down");
    assert_eq!(selected(&window, cx), session_row(newest));
    cx.simulate_keystrokes("shift-down");
    assert_eq!(selected(&window, cx), session_row(older));
    window
        .panel
        .read_with(cx, |panel, _| assert_eq!(panel.targets().len(), 2));
    cx.simulate_keystrokes("escape");
    window
        .panel
        .read_with(cx, |panel, _| assert_eq!(panel.targets().len(), 1));

    // To the project, which closes and opens.
    cx.simulate_keystrokes("left left");
    assert_eq!(row_count(&window, cx), 1);
    cx.simulate_keystrokes("right");
    assert_eq!(row_count(&window, cx), 3);

    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("old");
    cx.run_until_parked();
    assert_eq!(row_count(&window, cx), 2);
    cx.simulate_keystrokes("escape");
    assert_eq!(row_count(&window, cx), 3);
    cx.simulate_keystrokes("escape");
    window.panel.update_in(cx, |panel, window, cx| {
        assert!(!panel.is_searching);
        assert!(panel.focus_handle(cx).is_focused(window));
    });

    cx.simulate_keystrokes("down down f2");
    window
        .panel
        .read_with(cx, |panel, _| assert!(panel.rename.is_some()));
    cx.simulate_input("Renamed");
    cx.simulate_keystrokes("enter");
    cx.update(|_, cx| {
        let store = ThreadMetadataStore::global(cx);
        let titles = store
            .read(cx)
            .entries()
            .map(|metadata| metadata.display_title().to_string())
            .collect::<Vec<_>>();
        assert!(titles.contains(&"Renamed".to_string()), "{titles:?}");
    });
}

#[gpui::test]
async fn an_idle_session_with_a_job_has_a_clock(cx: &mut TestAppContext) {
    let (window, cx) = open_window(cx).await;
    cx.update(|_, cx| {
        agent::ThreadStore::init_global(cx);
        language_model::LanguageModelRegistry::test(cx);
    });
    let agents = window.workspace.update_in(cx, |workspace, window, cx| {
        let agents = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
        workspace.add_panel(agents.clone(), window, cx);
        agents
    });
    let terminal_id = agents
        .update_in(cx, |agents, window, cx| {
            agents.insert_test_agent_terminal("claude", "Fix it", window, cx)
        })
        .unwrap();
    settle(cx);
    let job = ScheduledJob {
        id: "1a2b3c4d".into(),
        schedule: "23 * * * *".into(),
        recurring: true,
        prompt: "Check the build".into(),
        runs_at: None,
        planned_at: None,
        after_limit: false,
    };
    let past = ScheduledJob {
        recurring: false,
        runs_at: Some(feather_schedules::now() - TimeDelta::hours(1)),
        ..job.clone()
    };
    for (jobs, count) in [(vec![job, past], 1), (Vec::new(), 0)] {
        agents.update_in(cx, |agents, window, cx| {
            agents.report_test_jobs(terminal_id, ReportedState::Done, Some(jobs), window, cx);
        });
        settle(cx);
        let waiting = window.panel.read_with(cx, |panel, cx| {
            let conversation = SessionConversation::Terminal(terminal_id);
            panel.list.read(cx).waiting_jobs(conversation)
        });
        assert_eq!(waiting.len(), count);
    }
}

#[gpui::test]
async fn archiving_a_session_with_a_job_asks_first(cx: &mut TestAppContext) {
    let (window, cx) = open_window(cx).await;
    cx.update(|_, cx| {
        agent::ThreadStore::init_global(cx);
        language_model::LanguageModelRegistry::test(cx);
    });
    let agents = window.workspace.update_in(cx, |workspace, window, cx| {
        let agents = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
        workspace.add_panel(agents.clone(), window, cx);
        agents
    });
    let terminal_id = agents
        .update_in(cx, |agents, window, cx| {
            agents.insert_test_agent_terminal("claude", "Fix it", window, cx)
        })
        .unwrap();
    let job = ScheduledJob {
        id: "1a2b3c4d".into(),
        schedule: "23 * * * *".into(),
        recurring: true,
        prompt: "Check the build".into(),
        runs_at: None,
        planned_at: None,
        after_limit: false,
    };
    agents.update_in(cx, |agents, window, cx| {
        let jobs = Some(vec![job.clone()]);
        agents.report_test_jobs(terminal_id, ReportedState::Done, jobs, window, cx);
    });
    settle(cx);

    let archive = |cx: &mut VisualTestContext| {
        window.panel.update_in(cx, |panel, window, cx| {
            let targets = vec![SessionConversation::Terminal(terminal_id)];
            panel.toggle_archived(targets, window, cx);
        });
        cx.run_until_parked();
    };
    let is_running = |cx: &mut VisualTestContext| {
        agents.read_with(cx, |agents, _| agents.has_terminal(terminal_id))
    };
    archive(cx);
    let (question, detail) = cx.pending_prompt().unwrap();
    assert!(question.contains("next scheduled run"), "{question}");
    assert_eq!(
        detail,
        "Scheduled jobs end: Check the build, every hour at :23."
    );
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
    assert!(is_running(cx));
    archive(cx);
    cx.simulate_prompt_answer("Archive");
    settle(cx);
    assert!(!is_running(cx));

    let session = session("/alpha", "Fix it", 1);
    let detail = delete_detail(&[&session], &[job], &[], false);
    assert!(
        detail.contains("Check the build, every hour at :23"),
        "{detail}"
    );
    assert!(!delete_detail(&[&session], &[], &[], false).contains("Scheduled"));
}

#[gpui::test]
async fn a_session_that_the_user_keeps_says_so_and_asks_before_it_ends(cx: &mut TestAppContext) {
    let (window, cx) = open_window(cx).await;
    cx.update(|_, cx| {
        agent::ThreadStore::init_global(cx);
        language_model::LanguageModelRegistry::test(cx);
    });
    let agents = window.workspace.update_in(cx, |workspace, window, cx| {
        let agents = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
        workspace.add_panel(agents.clone(), window, cx);
        agents
    });
    let [claude, gemini] = ["claude", "gemini"].map(|agent| {
        agents
            .update_in(cx, |agents, window, cx| {
                agents.insert_test_agent_terminal(agent, "Fix it", window, cx)
            })
            .unwrap()
    });
    agents.update_in(cx, |agents, window, cx| {
        agents.report_test_agent(claude, ReportedState::Done, window, cx);
    });
    let closed = SessionConversation::Thread(save_thread("Closed", path!("/alpha"), 1, cx));
    let sessions = [
        SessionConversation::Terminal(claude),
        SessionConversation::Terminal(gemini),
        closed,
    ];
    settle(cx);
    let toggle = |cx: &mut VisualTestContext| {
        window.panel.update(cx, |panel, cx| {
            panel.toggle_keep_running(sessions.to_vec(), cx);
        });
        settle(cx);
    };
    let are_kept = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let store = SessionStore::global(cx);
            sessions.map(|session| store.read(cx).keeps_running(session))
        })
    };
    let texts = |session: SessionConversation, cx: &mut VisualTestContext| {
        window
            .panel
            .read_with(cx, |panel, cx| panel.list.read(cx).keep_texts(session))
    };

    toggle(cx);
    assert_eq!(are_kept(cx), [false; 3], "no window can hide here");
    cx.update(|_, cx| cx.set_global(ClosedWindowsGoOn));
    toggle(cx);
    // Gemini does not tell what it does.
    assert_eq!(are_kept(cx), [true, false, true]);
    assert_eq!(texts(sessions[0], cx), ["Kept running by you"]);
    // Its tab is closed, and nothing of it runs.
    assert!(texts(closed, cx).is_empty());

    window.panel.update_in(cx, |panel, window, cx| {
        panel.toggle_archived(vec![sessions[0]], window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.pending_prompt().unwrap(),
        (
            "A session is kept running. Archive and end it?".to_string(),
            "Kept running by you.".to_string()
        )
    );
    cx.simulate_prompt_answer("Archive");
    settle(cx);
    agents.read_with(cx, |agents, _| assert!(!agents.has_terminal(claude)));
    assert!(texts(sessions[0], cx).is_empty());
    // Only the user turns it off.
    assert_eq!(are_kept(cx), [true, false, true]);
    toggle(cx);
    assert_eq!(are_kept(cx), [false; 3]);

    let session = session("/alpha", "Fix it", 1);
    let kept = ["Kept running by you".to_string()];
    let detail = delete_detail(&[&session], &[], &kept, false);
    assert!(detail.contains(" Kept running by you. "), "{detail}");
}

#[gpui::test]
async fn deleting_a_session_asks_first(cx: &mut TestAppContext) {
    let (window, cx) = open_window(cx).await;
    let thread_id = save_thread("Doomed", path!("/alpha"), 1, cx);
    settle(cx);
    cx.simulate_keystrokes("down down");
    assert_eq!(selected(&window, cx), session_row(thread_id));
    let is_saved = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            ThreadMetadataStore::global(cx)
                .read(cx)
                .entry(thread_id)
                .is_some()
        })
    };

    cx.simulate_keystrokes("delete");
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(is_saved(cx));
    assert_eq!(row_count(&window, cx), 2);

    cx.simulate_keystrokes("delete");
    cx.simulate_prompt_answer("Delete");
    cx.run_until_parked();
    assert!(!is_saved(cx));
    assert_eq!(row_count(&window, cx), 1);
}

#[gpui::test]
async fn a_session_is_pinned_archived_and_brought_back(cx: &mut TestAppContext) {
    let (window, cx) = open_window(cx).await;
    let thread_id = save_thread("Kept", path!("/alpha"), 1, cx);
    settle(cx);
    cx.simulate_keystrokes("down down");

    cx.dispatch_action(TogglePinned);
    settle(cx);
    // "Pinned", the session and the project, which has no other session.
    assert_eq!(row_count(&window, cx), 3);
    assert_eq!(selected(&window, cx), session_row(thread_id));

    cx.dispatch_action(ToggleArchived);
    settle(cx);
    assert_eq!(row_count(&window, cx), 1);

    window.panel.update(cx, |panel, cx| {
        panel.list.update(cx, |list, cx| {
            let options = ViewOptions {
                scope: Scope::Archived,
                ..list.options()
            };
            list.set_options(options, cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("home down");
    assert_eq!(selected(&window, cx), session_row(thread_id));
    cx.dispatch_action(ToggleArchived);
    settle(cx);
    cx.update(|_, cx| {
        let store = ThreadMetadataStore::global(cx);
        let metadata = store.read(cx).entry(thread_id);
        assert!(metadata.is_some_and(|metadata| !metadata.archived));
    });
}

#[gpui::test]
async fn a_session_of_a_deleted_folder_is_listed_and_does_not_open(cx: &mut TestAppContext) {
    let (window, cx) = open_window(cx).await;
    let thread_id = save_thread("Orphan", path!("/gone"), 1, cx);
    settle(cx);
    // This project, then the one of the session with its row.
    assert_eq!(row_count(&window, cx), 3);
    window.panel.read_with(cx, |panel, cx| {
        let facts = panel.list.read(cx).facts(&key(path!("/gone")));
        assert!(facts.is_some_and(|facts| facts.is_missing));
    });

    cx.simulate_keystrokes("down down down");
    assert_eq!(selected(&window, cx), session_row(thread_id));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    window.multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(multi_workspace.workspaces().count(), 1);
    });
    window.workspace.read_with(cx, |workspace, _| {
        assert!(!workspace.notification_ids().is_empty());
    });
}

#[gpui::test]
async fn the_arrow_of_a_project_opens_and_closes_it(cx: &mut TestAppContext) {
    let (window, cx) = open_window(cx).await;
    save_thread("Folded", path!("/alpha"), 1, cx);
    settle(cx);
    assert_eq!(row_count(&window, cx), 2);

    for rows_after_click in [1, 2] {
        let arrow = cx
            .debug_bounds("toggle-agent-session-row-0")
            .expect("the project has an arrow");
        cx.simulate_click(arrow.center(), Modifiers::none());
        settle(cx);
        assert_eq!(row_count(&window, cx), rows_after_click);
    }
}
