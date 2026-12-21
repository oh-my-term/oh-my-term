use crate::{
    helpers::{start_server, test_cookie},
    spawn_env::scrub_deploy_env,
};
use std::process::Command;

#[tokio::test]
async fn spawned_test_omts_ignores_parent_production_role() {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_omts"));
    cmd.env("OMT_ENV_ROLE", "production");
    scrub_deploy_env(&mut cmd);
    assert!(cmd
        .get_envs()
        .any(|(key, val)| key == "OMT_ENV_ROLE" && val.is_none()));
    cmd.env("OMT_ENV_ROLE", "testing");
    let server = start_server(cmd).await.unwrap();
    test_cookie(&server).await;
}

#[tokio::test]
async fn spawned_test_omts_without_scrub_rejects_production_role() {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_omts"));
    scrub_deploy_env(&mut cmd);
    cmd.env("OMT_ENV_ROLE", "production");
    let err = start_server(cmd)
        .await
        .err()
        .expect("test auth must fail closed");
    assert!(err.contains("OMT_ENV_ROLE must be testing"), "{err}");
}
