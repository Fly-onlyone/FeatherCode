use std::{
    io::Cursor,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use fs::{FakeFs, Fs};
use gpui::{Entity, SharedString, TestAppContext, VisualTestContext, px, size};
use http_client::{AsyncBody, FakeHttpClient, HttpClient, Response};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use project::{Project, WorktreeId};
use serde_json::json;
use settings::{
    BackgroundImageContent, BackgroundImageFill, BackgroundImagePlace, KeymapFile,
    LocalSettingsKind, LocalSettingsPath, SettingsContent, SettingsStore,
};
use theme::{ActiveTheme as _, BackdropFill, BackdropSide};
use url::Url;
use util::{path, rel_path::RelPath};
use workspace::{MultiWorkspace, Workspace};
use zed_actions::feather_backdrop::{SetBackgroundImage, SetBackgroundImageTo};

use crate::{
    BackgroundImage, Slot,
    dialog::{BackgroundImageDialog, Source},
    picture::{self, Location},
    project_image, user_image, wanted_image,
};

const RED: Rgba<u8> = Rgba([255, 0, 0, 255]);
const GREEN: Rgba<u8> = Rgba([0, 255, 0, 255]);
const BLUE: Rgba<u8> = Rgba([0, 0, 255, 255]);
const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);

/// Red and green above, blue and white below.
fn four_pixels() -> RgbaImage {
    RgbaImage::from_fn(2, 2, |x, y| match (x, y) {
        (0, 0) => RED,
        (1, 0) => GREEN,
        (0, 1) => BLUE,
        _ => WHITE,
    })
}

fn png(picture: RgbaImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(picture)
        .write_to(&mut bytes, ImageFormat::Png)
        .expect("a PNG file");
    bytes.into_inner()
}

fn image_at(path: &str) -> BackgroundImage {
    BackgroundImage {
        image: path.to_string(),
        opacity: 100,
        fill: BackgroundImageFill::Once,
        ..BackgroundImage::default()
    }
}

/// The pixels of the prepared picture, red first.
fn prepared(image: &BackgroundImage, smallest_tile: u32) -> RgbaImage {
    let prepared = picture::prepare(four_pixels(), image, smallest_tile);
    let size = prepared.size(0);
    let bytes = prepared
        .as_bytes(0)
        .expect("one frame")
        .chunks(4)
        .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], pixel[3]])
        .collect();
    RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, bytes).expect("whole pixels")
}

fn colors(picture: &RgbaImage) -> Vec<Rgba<u8>> {
    picture.pixels().copied().collect()
}

#[test]
fn an_image_survives_the_settings_file() {
    let image = BackgroundImage {
        image: "C:/pictures/lake.png".to_string(),
        opacity: 40,
        fill: BackgroundImageFill::Tile,
        place: BackgroundImagePlace::BottomRight,
        mirror_horizontally: true,
        mirror_vertically: false,
    };
    let mut settings = SettingsContent::default();
    Slot::EmptyFrame.write(Some(&image), &mut settings);
    let text = serde_json::to_string(&settings).expect("settings as text");
    let read: serde_json::Value = serde_json::from_str(&text).expect("the same as JSON");
    assert_eq!(
        read["background_image"],
        json!({
            "empty_frame": {
                "image": "C:/pictures/lake.png",
                "opacity": 40,
                "fill": "tile",
                "place": "bottom_right",
                "mirror_horizontally": true,
                "mirror_vertically": false,
            }
        })
    );
    let content: BackgroundImageContent =
        serde_json::from_value(read["background_image"]["empty_frame"].clone())
            .expect("the content");
    assert_eq!(BackgroundImage::from_content(&content), image);

    Slot::EmptyFrame.write(None, &mut settings);
    assert_eq!(settings.project.background_image, None);
}

#[test]
fn missing_keys_have_the_values_of_the_default_settings() {
    let defaults: BackgroundImage = BackgroundImage::from_content(&BackgroundImageContent {
        image: Some("  /a.png ".to_string()),
        opacity: Some(300),
        ..BackgroundImageContent::default()
    });
    assert_eq!(defaults.image, "/a.png");
    assert_eq!(defaults.opacity, 100);
    assert_eq!(BackgroundImage::default().opacity, 15);
    assert_eq!(defaults.backdrop_fill(), BackdropFill::Scale);
    assert_eq!(defaults.backdrop_place().horizontal, BackdropSide::Middle);
    let top_right = BackgroundImage {
        place: BackgroundImagePlace::TopRight,
        ..defaults
    }
    .backdrop_place();
    assert_eq!(top_right.horizontal, BackdropSide::End);
    assert_eq!(top_right.vertical, BackdropSide::Start);
}

#[test]
fn a_project_never_makes_feather_send_a_request() {
    let root = Path::new(path!("/project"));
    let web = "https://example.com/lake.png";
    let refused = |text: &str, root, is_trusted| {
        picture::locate(text, root, is_trusted)
            .expect_err("refused")
            .to_string()
    };
    assert!(refused(web, Some(root), true).contains("your own settings"));
    assert!(refused("art/lake.png", Some(root), false).contains("not trusted"));
    assert!(refused(web, Some(root), false).contains("not trusted"));
    assert!(refused("ftp://example.com/lake.png", None, true).contains("https://"));
    assert!(refused("lake.png", None, true).contains("whole path"));

    assert_eq!(
        picture::locate(web, None, true),
        Ok(Location::Web(Url::parse(web).expect("an address")))
    );
    assert_eq!(
        picture::locate("art/lake.png", Some(root), true),
        Ok(Location::File(root.join("art/lake.png")))
    );
    assert_eq!(
        picture::locate(path!("/lake.png"), None, true),
        Ok(Location::File(path!("/lake.png").into()))
    );
}

#[test]
fn a_picture_is_mirrored() {
    let image = image_at("a.png");
    assert_eq!(colors(&prepared(&image, 1)), [RED, GREEN, BLUE, WHITE]);
    let horizontally = BackgroundImage {
        mirror_horizontally: true,
        ..image.clone()
    };
    assert_eq!(
        colors(&prepared(&horizontally, 1)),
        [GREEN, RED, WHITE, BLUE]
    );
    let vertically = BackgroundImage {
        mirror_vertically: true,
        ..image
    };
    assert_eq!(colors(&prepared(&vertically, 1)), [BLUE, WHITE, RED, GREEN]);
    let both = BackgroundImage {
        mirror_vertically: true,
        ..horizontally
    };
    assert_eq!(colors(&prepared(&both, 1)), [WHITE, BLUE, GREEN, RED]);
}

#[test]
fn the_opacity_is_in_the_pixels() {
    let image = BackgroundImage {
        opacity: 15,
        ..image_at("a.png")
    };
    for pixel in prepared(&image, 1).pixels() {
        assert_eq!(pixel.0[3], 38);
    }
}

#[test]
fn a_small_tile_is_repeated_in_the_picture() {
    let image = BackgroundImage {
        fill: BackgroundImageFill::Tile,
        ..image_at("a.png")
    };
    let picture = prepared(&image, 5);
    assert_eq!(picture.dimensions(), (6, 6));
    for (x, y, pixel) in picture.enumerate_pixels() {
        assert_eq!(pixel, four_pixels().get_pixel(x % 2, y % 2));
    }
    // One copy keeps its size.
    assert_eq!(prepared(&image_at("a.png"), 5).dimensions(), (2, 2));
}

#[test]
fn what_is_no_picture_or_too_large_is_refused() {
    let problem = |bytes: &[u8]| picture::decode(bytes).expect_err("refused").to_string();
    assert!(problem(b"").contains("not a picture"));
    assert!(problem(b"<svg></svg>").contains("not a picture"));
    let mut damaged = png(four_pixels());
    damaged.truncate(damaged.len() / 2);
    assert!(picture::decode(&damaged).is_err());

    // A small file that says it is a very large picture.
    let mut huge = png(RgbaImage::new(1, 1));
    huge[16..20].copy_from_slice(&60_000_u32.to_be_bytes());
    huge[20..24].copy_from_slice(&60_000_u32.to_be_bytes());
    assert!(picture::decode(&huge).is_err());
    assert!(problem(&png(RgbaImage::new(8193, 1))).contains("8193 × 1"));

    assert_eq!(
        picture::decode(&png(four_pixels())).expect("a picture"),
        four_pixels()
    );
}

#[test]
fn a_moving_picture_shows_its_first_frame() {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        for color in [RED, BLUE] {
            encoder
                .encode_frame(image::Frame::new(RgbaImage::from_pixel(2, 2, color)))
                .expect("a frame");
        }
    }
    let picture = picture::decode(&bytes).expect("a picture");
    assert_eq!(picture.dimensions(), (2, 2));
    assert_eq!(picture.get_pixel(0, 0), &RED);
}

fn client(
    content_type: &'static str,
    body: Vec<u8>,
    requests: Arc<AtomicUsize>,
) -> Arc<dyn HttpClient> {
    FakeHttpClient::create(move |_| {
        requests.fetch_add(1, Ordering::SeqCst);
        let body = body.clone();
        async move {
            Ok(Response::builder()
                .status(200)
                .header("Content-Type", content_type)
                .body(AsyncBody::from(body))?)
        }
    })
}

#[gpui::test]
async fn a_picture_from_the_web_is_kept(cx: &mut TestAppContext) {
    let fs: Arc<dyn Fs> = FakeFs::new(cx.executor());
    let requests = Arc::new(AtomicUsize::new(0));
    let http_client = client("image/png", png(four_pixels()), requests.clone());
    let location = Location::Web(Url::parse("https://example.com/a.png").expect("an address"));
    for (is_fresh, expected) in [(false, 1), (false, 1), (true, 2)] {
        let picture = picture::load(&location, is_fresh, fs.clone(), http_client.clone())
            .await
            .expect("a picture");
        assert_eq!(picture, four_pixels());
        assert_eq!(requests.load(Ordering::SeqCst), expected);
    }

    // Without an answer the copy is used.
    let no_answer = FakeHttpClient::create(|_| async { Err(anyhow::anyhow!("offline")) });
    let picture = picture::load(&location, true, fs.clone(), no_answer)
        .await
        .expect("the copy");
    assert_eq!(picture, four_pixels());

    let page = client("text/html; charset=utf-8", b"<html>".to_vec(), requests);
    let location = Location::Web(Url::parse("https://example.com/page").expect("an address"));
    let problem = picture::load(&location, false, fs, page)
        .await
        .expect_err("a page is no picture");
    assert!(problem.contains("no picture"), "{problem}");
}

#[gpui::test]
async fn a_file_that_is_missing_or_a_folder_gets_a_sentence(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/pictures"), json!({ "folder": {} }))
        .await;
    let http_client = client("image/png", Vec::new(), Arc::default());
    for (name, expected) in [("none.png", "does not exist"), ("folder", "is a folder")] {
        let location = Location::File(Path::new(path!("/pictures")).join(name));
        let problem = picture::load(&location, false, fs.clone(), http_client.clone())
            .await
            .expect_err("no picture");
        assert!(problem.contains(expected), "{problem}");
    }
}

struct Setup {
    fs: Arc<FakeFs>,
    project: Entity<Project>,
    worktree_id: WorktreeId,
    workspace: Entity<Workspace>,
}

/// A window with a project, which has a picture and a file.
async fn setup(cx: &mut TestAppContext) -> (Setup, &mut VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/project"),
        json!({ "main.rs": "fn main() {}", "art": {} }),
    )
    .await;
    for path in [path!("/project/art/four.png"), path!("/pictures/four.png")] {
        fs.create_dir(Path::new(path).parent().expect("a folder"))
            .await
            .expect("the folder");
        fs.insert_file(path, png(four_pixels())).await;
    }
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        <dyn Fs>::set_global(fs.clone(), cx);
        crate::init(cx);
        for asset_path in [
            settings::DEFAULT_KEYMAP_PATH,
            "keymaps/feather/default.json",
        ] {
            let bindings = KeymapFile::load_asset_allow_partial_failure(asset_path, cx)
                .expect("the keymap can be read");
            cx.bind_keys(bindings);
        }
    });
    let project = Project::test(fs.clone(), [Path::new(path!("/project"))], cx).await;
    let worktree_id = project.read_with(cx, |project, cx| {
        let worktree = project.visible_worktrees(cx).next().expect("one folder");
        worktree.read(cx).id()
    });
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    cx.run_until_parked();
    (
        Setup {
            fs,
            project,
            worktree_id,
            workspace,
        },
        cx,
    )
}

fn set_user_image(slot: Slot, image: Option<BackgroundImage>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        SettingsStore::update(cx, |store, cx| {
            store.update_user_settings(cx, |settings| slot.write(image.as_ref(), settings));
        });
    });
    cx.run_until_parked();
}

fn set_project_settings(worktree_id: WorktreeId, text: Option<&str>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        SettingsStore::update(cx, |store, cx| {
            store
                .set_local_settings(
                    worktree_id,
                    LocalSettingsPath::InWorktree(RelPath::empty_arc()),
                    LocalSettingsKind::Settings,
                    text,
                    cx,
                )
                .expect("settings of a project");
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn the_project_wins_over_the_user(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    let slot = Slot::EditorAndTools;
    let wanted = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| wanted_image(slot, &setup.project, cx))
            .map(|wanted| wanted.map(|(location, image)| (location, image.opacity)))
    };
    assert_eq!(wanted(cx), None);

    let of_the_user = BackgroundImage {
        opacity: 60,
        ..image_at(path!("/pictures/four.png"))
    };
    set_user_image(slot, Some(of_the_user.clone()), cx);
    cx.update(|_, cx| assert_eq!(user_image(slot, cx), of_the_user));
    let from_the_user = Some(Ok((Location::File(path!("/pictures/four.png").into()), 60)));
    assert_eq!(wanted(cx), from_the_user);

    // Only the other image is in the settings of the project.
    set_project_settings(
        setup.worktree_id,
        Some(r#"{ "background_image": { "empty_frame": { "image": "art/four.png" } } }"#),
        cx,
    );
    assert_eq!(wanted(cx), from_the_user);

    set_project_settings(
        setup.worktree_id,
        Some(r#"{ "background_image": { "editor_and_tools": { "image": "art/four.png" } } }"#),
        cx,
    );
    assert_eq!(
        wanted(cx),
        Some(Ok((
            Location::File(Path::new(path!("/project")).join("art/four.png")),
            15
        )))
    );

    set_project_settings(
        setup.worktree_id,
        Some(
            r#"{ "background_image": { "editor_and_tools": { "image": "https://example.com/a" } } }"#,
        ),
        cx,
    );
    assert!(matches!(wanted(cx), Some(Err(_))));

    // A project can say that it has no image.
    set_project_settings(
        setup.worktree_id,
        Some(r#"{ "background_image": { "editor_and_tools": { "image": "" } } }"#),
        cx,
    );
    assert_eq!(wanted(cx), None);

    set_project_settings(setup.worktree_id, None, cx);
    assert_eq!(wanted(cx), from_the_user);
}

#[gpui::test]
async fn a_window_gets_its_image_and_loses_it_again(cx: &mut TestAppContext) {
    let (_setup, cx) = setup(cx).await;
    let shown = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let backdrops =
                theme::window_backdrops(window.window_handle().window_id(), cx).cloned();
            backdrops.map(|backdrops| {
                (
                    backdrops.editor_and_tools.is_some(),
                    backdrops.empty_frame.is_some(),
                )
            })
        })
    };
    let theme = cx.update(|_, cx| cx.theme().clone());
    assert_eq!(shown(cx), None);

    set_user_image(
        Slot::EmptyFrame,
        Some(image_at(path!("/pictures/four.png"))),
        cx,
    );
    assert_eq!(shown(cx), Some((false, true)));
    set_user_image(
        Slot::EditorAndTools,
        Some(image_at(path!("/pictures/four.png"))),
        cx,
    );
    assert_eq!(shown(cx), Some((true, true)));

    // One that cannot be read takes the old one away.
    set_user_image(
        Slot::EditorAndTools,
        Some(image_at(path!("/pictures/none.png"))),
        cx,
    );
    assert_eq!(shown(cx), Some((false, true)));

    // Nothing is seen of a picture with the opacity 0.
    for slot in Slot::ALL {
        set_user_image(
            slot,
            Some(BackgroundImage {
                opacity: 0,
                ..image_at(path!("/pictures/four.png"))
            }),
            cx,
        );
    }
    assert_eq!(shown(cx), None);
    cx.update(|_, cx| assert!(Arc::ptr_eq(&theme, cx.theme())));
}

#[gpui::test]
async fn a_picture_that_changes_is_read_again(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    let path = Path::new(path!("/pictures/four.png"));
    let width = |cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_secs(10));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let window_id = window.window_handle().window_id();
            let backdrop = theme::window_backdrops(window_id, cx)?
                .editor_and_tools
                .as_ref()?;
            Some(backdrop.picture.size(0).width.0)
        })
    };
    set_user_image(
        Slot::EditorAndTools,
        Some(image_at(path!("/pictures/four.png"))),
        cx,
    );
    assert_eq!(width(cx), Some(2));

    setup.fs.insert_file(path, png(RgbaImage::new(3, 3))).await;
    assert_eq!(width(cx), Some(3));

    // Half of a file, as another program writes it.
    let mut half = png(RgbaImage::new(4, 4));
    let whole = half.clone();
    half.truncate(20);
    setup.fs.insert_file(path, half).await;
    assert_eq!(width(cx), Some(3));
    setup.fs.insert_file(path, whole).await;
    assert_eq!(width(cx), Some(4));

    setup
        .fs
        .remove_file(path, Default::default())
        .await
        .expect("the file is removed");
    assert_eq!(width(cx), Some(4));
    setup.fs.insert_file(path, png(RgbaImage::new(5, 5))).await;
    assert_eq!(width(cx), Some(5));

    set_user_image(Slot::EditorAndTools, None, cx);
    assert_eq!(width(cx), None);
}

fn dialog(setup: &Setup, cx: &mut VisualTestContext) -> Option<Entity<BackgroundImageDialog>> {
    setup.workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<BackgroundImageDialog>(cx)
    })
}

fn wait_for_the_picture(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
}

fn problem(dialog: &Entity<BackgroundImageDialog>, cx: &mut VisualTestContext) -> SharedString {
    dialog.read_with(cx, |dialog, _| match &dialog.sources[0] {
        Source::Failed(problem) => problem.clone(),
        Source::Empty => "empty".into(),
        Source::Loading => "loading".into(),
        Source::Ready(_) => "ready".into(),
    })
}

async fn user_settings(setup: &Setup) -> String {
    let fs: Arc<dyn Fs> = setup.fs.clone();
    SettingsStore::load_settings(&fs).await.unwrap_or_default()
}

/// Goes on with Tab until `is_there`.
fn tab_until(
    dialog: &Entity<BackgroundImageDialog>,
    is_there: impl Fn(&BackgroundImageDialog, &gpui::Window) -> bool,
    cx: &mut VisualTestContext,
) {
    for _ in 0..20 {
        if dialog.update_in(cx, |dialog, window, _| is_there(dialog, window)) {
            return;
        }
        cx.simulate_keystrokes("tab");
    }
    panic!("Tab does not reach the field");
}

#[gpui::test]
async fn the_dialog_works_with_the_keyboard(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    cx.dispatch_action(SetBackgroundImage);
    cx.run_until_parked();
    let dialog_view = dialog(&setup, cx).expect("the dialog");

    cx.simulate_input(path!("/pictures/fou"));
    wait_for_the_picture(cx);
    assert!(problem(&dialog_view, cx).contains("does not exist"));
    // A picture that cannot be read is not saved.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(dialog(&setup, cx).is_some());
    cx.simulate_input("r.png");
    wait_for_the_picture(cx);
    assert_eq!(problem(&dialog_view, cx).as_ref(), "ready");

    tab_until(
        &dialog_view,
        |dialog, window| dialog.opacity_focus.is_focused(window),
        cx,
    );
    cx.simulate_keystrokes("right right left up pageup");
    tab_until(
        &dialog_view,
        |dialog, window| dialog.place_focus.is_focused(window),
        cx,
    );
    cx.simulate_keystrokes("left up up");
    dialog_view.read_with(cx, |dialog, _| {
        let image = &dialog.drafts[0].image;
        assert_eq!(image.opacity, 27);
        assert_eq!(image.place, BackgroundImagePlace::TopLeft);
    });

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(dialog(&setup, cx).is_none());
    let settings = user_settings(&setup).await;
    for expected in ["four.png", "\"opacity\": 27", "\"place\": \"top_left\""] {
        assert!(settings.contains(expected), "{expected} in {settings}");
    }
}

#[gpui::test]
async fn escape_changes_nothing(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    let before = user_settings(&setup).await;
    cx.dispatch_action(SetBackgroundImageTo {
        path: path!("/pictures/four.png").into(),
    });
    wait_for_the_picture(cx);
    let dialog_view = dialog(&setup, cx).expect("the dialog");
    assert_eq!(problem(&dialog_view, cx).as_ref(), "ready");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(dialog(&setup, cx).is_none());
    assert_eq!(user_settings(&setup).await, before);
}

#[gpui::test]
async fn an_image_of_the_project_goes_into_its_settings(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    cx.dispatch_action(SetBackgroundImageTo {
        path: path!("/project/art/four.png").into(),
    });
    wait_for_the_picture(cx);
    let dialog_view = dialog(&setup, cx).expect("the dialog");
    dialog_view.update_in(cx, |dialog, window, cx| {
        dialog.set_only_this_project(true, window, cx)
    });
    wait_for_the_picture(cx);
    assert_eq!(problem(&dialog_view, cx).as_ref(), "ready");
    dialog_view.update_in(cx, |dialog, window, cx| {
        dialog.confirm(&menu::Confirm, window, cx)
    });
    cx.run_until_parked();
    assert!(dialog(&setup, cx).is_none());

    let text = setup
        .fs
        .load(Path::new(path!("/project/.zed/settings.json")))
        .await
        .expect("the settings of the project");
    // From the folder of the project, so that it is right on every computer.
    assert!(text.contains("\"image\": \"art/four.png\""), "{text}");
    assert!(!user_settings(&setup).await.contains("four.png"));

    set_project_settings(setup.worktree_id, Some(&text), cx);
    cx.update(|_, cx| {
        let image = project_image(Slot::EditorAndTools, setup.worktree_id, cx);
        assert_eq!(image.expect("an image").image, "art/four.png");
    });
}

#[gpui::test]
async fn clear_takes_the_image_out_of_the_settings(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    let text = json!({
        "background_image": {
            "editor_and_tools": { "image": path!("/pictures/four.png") },
            "empty_frame": { "image": path!("/pictures/four.png"), "opacity": 33 },
        }
    })
    .to_string();
    setup
        .fs
        .create_dir(paths::settings_file().parent().expect("a folder"))
        .await
        .expect("the folder");
    setup
        .fs
        .insert_file(paths::settings_file(), text.clone().into_bytes())
        .await;
    cx.update(|_, cx| {
        SettingsStore::update(cx, |store, cx| {
            store.set_user_settings(&text, cx).unwrap();
        });
    });
    cx.dispatch_action(SetBackgroundImage);
    wait_for_the_picture(cx);
    let dialog_view = dialog(&setup, cx).expect("the dialog");
    dialog_view.update_in(cx, |dialog, window, cx| dialog.clear(window, cx));
    cx.run_until_parked();
    assert!(dialog(&setup, cx).is_none());
    let settings = user_settings(&setup).await;
    assert!(!settings.contains("editor_and_tools"), "{settings}");
    assert!(settings.contains("\"opacity\":33") || settings.contains("\"opacity\": 33"));
}

#[gpui::test]
async fn the_dialog_fits_a_low_window(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    cx.dispatch_action(SetBackgroundImage);
    cx.run_until_parked();
    let dialog_view = dialog(&setup, cx).expect("the dialog");

    cx.simulate_resize(size(px(1024.), px(620.)));
    cx.run_until_parked();
    let preview = cx
        .debug_bounds("background-image-preview")
        .expect("the preview");
    assert!(preview.size.height < px(200.), "{preview:?}");

    cx.simulate_resize(size(px(1024.), px(400.)));
    cx.run_until_parked();
    let body = cx.debug_bounds("background-image-body").expect("the form");
    assert!(body.bottom() < px(400.), "{body:?}");
    let can_scroll = dialog_view.read_with(cx, |dialog, _| dialog.scroll_handle.max_offset().y);
    assert!(can_scroll > px(0.), "{can_scroll:?}");
}
