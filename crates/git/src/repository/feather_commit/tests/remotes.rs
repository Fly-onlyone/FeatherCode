use super::*;
use pretty_assertions::assert_eq;

#[gpui::test]
async fn remotes_are_added_changed_and_removed(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("a.txt", "one\n");
    repository.commit_all("base");
    let git = &repository.git;
    let environment = &repository.environment;
    assert_eq!(git.configured_remotes(environment).await.unwrap(), []);

    git.add_remote("origin", "https://example.com/one.git", environment)
        .await
        .unwrap();
    repository.run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    repository.run(&["config", "branch.main.remote", "origin"]);
    repository.run(&["config", "branch.main.merge", "refs/heads/main"]);
    let remotes = git.configured_remotes(environment).await.unwrap();
    assert_eq!(
        remotes,
        [ConfiguredRemote {
            name: "origin".into(),
            url: "https://example.com/one.git".into(),
            branch_count: 1,
            followers: vec!["main".into()],
        }]
    );
    let origin = &remotes[0];

    for (name, url) in [
        ("origin", "https://example.com/two.git"),
        ("", "https://example.com/two.git"),
        ("-x", "https://example.com/two.git"),
        ("a b", "https://example.com/two.git"),
        ("other", ""),
        ("other", "--upload-pack=x"),
    ] {
        git.add_remote(name, url, environment).await.unwrap_err();
    }
    assert_eq!(repository.run(&["remote"]), "origin");

    git.change_remote(
        origin,
        "upstream",
        "https://example.com/two.git",
        environment,
    )
    .await
    .unwrap();
    assert_eq!(
        repository.run(&["remote", "get-url", "upstream"]),
        "https://example.com/two.git"
    );
    assert_eq!(
        repository.run(&["config", "branch.main.remote"]),
        "upstream"
    );
    // The list on the screen is old now.
    git.remove_remote_settings(origin, environment)
        .await
        .unwrap_err();
    git.change_remote(origin, "origin", "https://example.com/x.git", environment)
        .await
        .unwrap_err();
    assert_eq!(repository.run(&["remote"]), "upstream");

    let remotes = git.configured_remotes(environment).await.unwrap();
    git.remove_remote_settings(&remotes[0], environment)
        .await
        .unwrap();
    assert_eq!(repository.run(&["remote"]), "");
}
