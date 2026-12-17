//! Dependency direction checks run by `cargo make lint-deps`.
//!
//! The fixtures prove that each rule rejects the forms a violation can take, and the final tests apply the rules to
//! the production tree without exemptions.

mod checker;

use std::path::{Path, PathBuf};

use checker::{
    CrateSpec, DAEMON_CRATE, DependencyChecker, ENGINE_CRATE, RULE_ENGINE_PUBLIC_REEXPORT, RULE_ENGINE_TO_ENTRYPOINT, RULE_GENERATED_OUTSIDE_INTERFACE, RULE_USECASE_TO_INTERFACE,
    RULE_WORKER_TO_SERVICE, SourceUnit, Violation,
};

/// Builds the inputs of the checks from in-memory fixtures and from the production tree.
struct Fixture;

impl Fixture {
    fn specs() -> Vec<CrateSpec> {
        vec![
            CrateSpec::new(DAEMON_CRATE, &["omnius-axus-interface", "omnius-axus-engine", "axum", "tokio"]),
            CrateSpec::new(ENGINE_CRATE, &["tokio", "serde"]),
        ]
    }

    fn check(files: &[(&str, &str, &str)]) -> Vec<Violation> {
        let units: Vec<SourceUnit> = files
            .iter()
            .map(|(crate_name, path, source)| SourceUnit {
                crate_name: (*crate_name).to_string(),
                path: (*path).to_string(),
                source: (*source).to_string(),
            })
            .collect();
        DependencyChecker::check_sources(&Self::specs(), &units).expect("fixtures parse")
    }

    fn rules(files: &[(&str, &str, &str)]) -> Vec<&'static str> {
        Self::check(files).into_iter().map(|violation| violation.rule).collect()
    }

    fn assert_rejected(rule: &str, files: &[(&str, &str, &str)]) {
        let found = Self::check(files);
        assert!(
            found.iter().any(|violation| violation.rule == rule),
            "expected `{rule}` for {files:?}, found {:?}",
            found.iter().map(ToString::to_string).collect::<Vec<_>>()
        );
    }

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("the workspace root exists")
    }

    fn read_sources(root: &Path, crate_name: &str) -> Vec<SourceUnit> {
        let mut units = Vec::new();
        Self::walk(root, root, crate_name, &mut units);
        units
    }

    fn walk(directory: &Path, base: &Path, crate_name: &str, units: &mut Vec<SourceUnit>) {
        let mut entries: Vec<_> = std::fs::read_dir(directory)
            .expect("source directory is readable")
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                Self::walk(&path, base, crate_name, units);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                units.push(SourceUnit {
                    crate_name: crate_name.to_string(),
                    path: path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"),
                    source: std::fs::read_to_string(&path).expect("source is UTF-8"),
                });
            }
        }
    }
}

#[test]
fn the_interface_may_name_the_generated_crate() {
    let source = "use omnius_axus_interface::models;\nfn run() -> models::Health { omnius_axus_interface::models::Health::new(true) }";
    assert!(Fixture::rules(&[(DAEMON_CRATE, "interface/features/health.rs", source)]).is_empty());
    assert!(Fixture::rules(&[(DAEMON_CRATE, "interface.rs", source)]).is_empty());
}

#[test]
fn a_generated_import_outside_the_interface_is_rejected() {
    Fixture::assert_rejected(
        RULE_GENERATED_OUTSIDE_INTERFACE,
        &[(DAEMON_CRATE, "state.rs", "use omnius_axus_interface::models::Publication;")],
    );
    Fixture::assert_rejected(
        RULE_GENERATED_OUTSIDE_INTERFACE,
        &[(DAEMON_CRATE, "usecase/publish.rs", "use omnius_axus_interface::{apis, models};")],
    );
}

#[test]
fn a_generated_alias_outside_the_interface_is_rejected() {
    Fixture::assert_rejected(
        RULE_GENERATED_OUTSIDE_INTERFACE,
        &[(DAEMON_CRATE, "state.rs", "use omnius_axus_interface as api;\nfn f() -> api::models::Health { todo!() }")],
    );
    Fixture::assert_rejected(
        RULE_GENERATED_OUTSIDE_INTERFACE,
        &[(
            DAEMON_CRATE,
            "state.rs",
            "extern crate omnius_axus_interface as api;\nfn f() { let _ = api::models::Health::new(true); }",
        )],
    );
    Fixture::assert_rejected(
        RULE_GENERATED_OUTSIDE_INTERFACE,
        &[(
            DAEMON_CRATE,
            "state.rs",
            "use omnius_axus_interface::{self as api};\nfn f() { let _ = api::models::Health::new(true); }",
        )],
    );
    Fixture::assert_rejected(
        RULE_GENERATED_OUTSIDE_INTERFACE,
        &[(
            DAEMON_CRATE,
            "state.rs",
            "use omnius_axus_interface::models as m;\nfn f() { let _ = m::Health::new(true); }",
        )],
    );
}

#[test]
fn a_qualified_generated_path_outside_the_interface_is_rejected() {
    Fixture::assert_rejected(
        RULE_GENERATED_OUTSIDE_INTERFACE,
        &[(DAEMON_CRATE, "usecase/publish.rs", "fn f() { let _ = omnius_axus_interface::models::Health::new(true); }")],
    );
    Fixture::assert_rejected(
        RULE_GENERATED_OUTSIDE_INTERFACE,
        &[(DAEMON_CRATE, "usecase/publish.rs", "fn f() -> ::omnius_axus_interface::models::Health { todo!() }")],
    );
    Fixture::assert_rejected(
        RULE_GENERATED_OUTSIDE_INTERFACE,
        &[(DAEMON_CRATE, "usecase/publish.rs", "fn f() { helper!(omnius_axus_interface::models::Health); }")],
    );
}

#[test]
fn a_generated_re_export_is_followed_to_its_users() {
    let reexport = (DAEMON_CRATE, "state.rs", "pub use omnius_axus_interface::models;");
    Fixture::assert_rejected(RULE_GENERATED_OUTSIDE_INTERFACE, &[reexport]);
    let found = Fixture::check(&[reexport, (DAEMON_CRATE, "usecase/publish.rs", "use crate::state::models::Health;")]);
    assert!(
        found
            .iter()
            .any(|violation| violation.file.ends_with("usecase/publish.rs") && violation.rule == RULE_GENERATED_OUTSIDE_INTERFACE),
        "the user of the re-export is rejected too: {found:?}"
    );
}

#[test]
fn a_use_case_importing_the_interface_is_rejected() {
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[(DAEMON_CRATE, "usecase/publish.rs", "use crate::interface::server::ApiServer;")],
    );
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[(DAEMON_CRATE, "usecase/publish.rs", "use crate::{interface::error::ApiError, state::DaemonState};")],
    );
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[(DAEMON_CRATE, "usecase/publish.rs", "use super::super::interface::error::ApiError;")],
    );
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[(DAEMON_CRATE, "usecase/nested/publish.rs", "use super::super::super::interface::error::ApiError;")],
    );
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[(
            DAEMON_CRATE,
            "usecase/publish.rs",
            "use crate::interface as http;\nfn f() { let _ = http::error::ApiError::internal(); }",
        )],
    );
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[(
            DAEMON_CRATE,
            "usecase.rs",
            "use crate as app;\nfn f() { let _ = app::interface::error::ApiError::internal(); }",
        )],
    );
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[(DAEMON_CRATE, "usecase/publish.rs", "fn f() { let _ = crate::interface::error::ApiError::internal(); }")],
    );
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[(DAEMON_CRATE, "usecase/publish.rs", "fn f() { helper!(crate::interface::error::ApiError); }")],
    );
    Fixture::assert_rejected(RULE_USECASE_TO_INTERFACE, &[(DAEMON_CRATE, "usecase/publish.rs", "use crate::*;")]);
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[(
            DAEMON_CRATE,
            "usecase/publish.rs",
            "mod inner { fn f() { let _ = super::super::super::interface::server::ApiServer; } }",
        )],
    );
}

#[test]
fn a_use_case_reaching_the_interface_through_a_re_export_is_rejected() {
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[
            (DAEMON_CRATE, "state.rs", "pub use crate::interface::error::ApiError;"),
            (DAEMON_CRATE, "usecase/publish.rs", "use crate::state::ApiError;"),
        ],
    );
    Fixture::assert_rejected(
        RULE_USECASE_TO_INTERFACE,
        &[
            (DAEMON_CRATE, "bridge.rs", "pub use crate::interface as web;"),
            (DAEMON_CRATE, "usecase/publish.rs", "fn f() { let _ = crate::bridge::web::error::ApiError::internal(); }"),
        ],
    );
}

#[test]
fn an_engine_dependency_on_an_entrypoint_is_rejected() {
    Fixture::assert_rejected(RULE_ENGINE_TO_ENTRYPOINT, &[(ENGINE_CRATE, "service.rs", "use omnius_axus_daemon::config::DaemonConfig;")]);
    Fixture::assert_rejected(RULE_ENGINE_TO_ENTRYPOINT, &[(ENGINE_CRATE, "service.rs", "use omnius_axus_interface::models;")]);
    Fixture::assert_rejected(
        RULE_ENGINE_TO_ENTRYPOINT,
        &[(
            ENGINE_CRATE,
            "service.rs",
            "use omnius_axus_daemon as host;\nfn f() { let _ = host::config::DaemonConfig::default(); }",
        )],
    );
    Fixture::assert_rejected(
        RULE_ENGINE_TO_ENTRYPOINT,
        &[(ENGINE_CRATE, "service.rs", "fn f() { let _ = omnius_axus_interface::models::Health::new(true); }")],
    );
    Fixture::assert_rejected(
        RULE_ENGINE_TO_ENTRYPOINT,
        &[(ENGINE_CRATE, "model.rs", "pub use omnius_axus_interface::models::Publication;")],
    );
}

#[test]
fn a_public_re_export_of_engine_internals_is_rejected() {
    for source in [
        "pub use crate::core::file_exchanger::PublicationView;",
        "pub use crate::core::file_exchanger::*;",
        "pub use crate::core::file_exchanger::{Publication, SubscribedFile};",
        "pub use crate::service::publication::repo::PublicationRecord;",
        "pub use crate::service::subscription::store::SubscriptionStore as Store;",
        "pub use crate::base::storage::KeyValueRocksdbStorage;",
        "pub use crate::protocol::MessageCodec;",
    ] {
        Fixture::assert_rejected(RULE_ENGINE_PUBLIC_REEXPORT, &[(ENGINE_CRATE, "model.rs", source)]);
    }
    // A re-export through another public module is followed to the internal item.
    Fixture::assert_rejected(
        RULE_ENGINE_PUBLIC_REEXPORT,
        &[
            (ENGINE_CRATE, "model.rs", "pub use crate::service::view::PublicationView;"),
            (ENGINE_CRATE, "service.rs", "pub mod view;"),
            (ENGINE_CRATE, "service/view.rs", "pub use crate::core::file_exchanger::PublicationView;"),
        ],
    );
}

#[test]
fn approved_public_re_exports_and_internal_re_exports_pass() {
    for (path, source) in [
        ("model.rs", "pub use crate::generated::axus::model::{ProfileMessage, ProfileMessageBody};"),
        ("model.rs", "pub use crate::model::publication::Publication;"),
        ("model.rs", "pub(crate) use crate::core::node_finder::NodeFinderIntervals;"),
        ("model.rs", "use crate::core::file_exchanger::PublicationView;"),
        ("core/file_exchanger.rs", "pub use crate::core::file_exchanger::model::*;"),
        ("core/file_exchanger/model.rs", "pub use self::store::PublicationView;"),
        ("lib.rs", "pub use error::*;"),
    ] {
        assert!(Fixture::rules(&[(ENGINE_CRATE, path, source)]).is_empty(), "{path}: {source}");
    }
}

#[test]
fn a_worker_naming_a_concrete_service_in_production_code_is_rejected() {
    for (path, source) in [
        ("core/file_exchanger/session_worker.rs", "use crate::service::publication::PublicationService;"),
        (
            "core/file_exchanger/session_worker.rs",
            "use crate::service::{subscription::SubscriptionService, node::NodeService};",
        ),
        ("core/profile_exchanger/task_accepter.rs", "use crate::service::*;"),
        ("core/node_finder/task_lookup.rs", "fn f() { let _ = crate::service::node::NodeService::new; }"),
        (
            "core/file_exchanger/file_exchanger.rs",
            "use crate::service as services;\nfn f(_: &services::publication::PublicationService) {}",
        ),
        ("core/file_exchanger/file_exchanger.rs", "use super::super::super::service::auth::AuthService;"),
        ("core/profile_exchanger/profile_exchanger.rs", "pub use crate::service::profile::ProfileService;"),
        (
            "core/file_exchanger/choke_manager.rs",
            "#[cfg(not(test))]\nuse crate::service::publication::PublicationService;",
        ),
        // A test module before the production code does not exempt what follows it.
        (
            "core/file_exchanger/serve_queue.rs",
            "#[cfg(test)]\nmod tests { use crate::service::publication::TestFilePublisher; }\nuse crate::service::publication::PublicationService;",
        ),
    ] {
        let found = Fixture::rules(&[(ENGINE_CRATE, path, source)]);
        assert!(found.contains(&RULE_WORKER_TO_SERVICE), "{path}: {source}: {found:?}");
    }
}

#[test]
fn worker_tests_may_build_a_concrete_service_as_a_fixture() {
    for source in [
        "#[cfg(test)]\nmod tests {\n    use crate::service::publication::TestFilePublisher;\n    fn f() { let _ = crate::service::profile::TestProfileStore::open; }\n}",
        "#[cfg(test)]\nuse crate::service::publication::TestFilePublisher;",
        "#[cfg(test)]\nfn fixture() { let _ = crate::service::publication::TestFilePublisher::new; }",
        "#[cfg(all(test, unix))]\nmod tests { use crate::service::profile::TestProfileStore; }",
        "#[cfg(test)]\nstruct Fixture { service: crate::service::publication::TestFilePublisher }",
        "#[cfg(test)]\nconst FIXTURE: Option<crate::service::profile::TestProfileStore> = None;",
        "struct Worker;\n#[cfg(test)]\nimpl Worker { fn fixture() { let _ = crate::service::publication::TestFilePublisher::new; } }",
        "struct Worker;\nimpl Worker {\n    #[cfg(test)]\n    fn fixture() { let _ = crate::service::publication::TestFilePublisher::new; }\n}",
        "#[cfg(test)]\ntrait Fixture { fn open(&self) -> crate::service::profile::TestProfileStore; }",
    ] {
        let found = Fixture::rules(&[(ENGINE_CRATE, "core/file_exchanger/file_exchanger.rs", source)]);
        assert!(found.is_empty(), "{source}: {found:?}");
    }
}

#[test]
fn a_worker_may_use_shared_values_and_its_own_interfaces_and_services_may_use_workers() {
    let worker = "use crate::model::Publication;\nuse crate::core::file_exchanger::ProvidedBlocks;\nuse crate::base::runtime::Shutdown;";
    let service = "use crate::core::file_exchanger::{FetchedBlocks, ProvidedBlocks};\nuse crate::service::file_name::FileName;";
    assert!(
        Fixture::rules(&[
            (ENGINE_CRATE, "core/file_exchanger/session_worker.rs", worker),
            (ENGINE_CRATE, "service/subscription.rs", service),
        ])
        .is_empty()
    );
}

#[test]
fn an_engine_manifest_naming_an_entrypoint_is_rejected() {
    let manifest = |dependencies: &str| format!("[package]\nname = \"omnius-axus-engine\"\n\n{dependencies}\n");
    for dependencies in [
        "[dependencies]\nomnius-axus-daemon = { path = \"../../entrypoints/daemon\" }",
        "[dependencies]\nomnius-axus-interface = { path = \"../../entrypoints/interface\" }",
        "[dependencies]\napi = { package = \"omnius-axus-interface\", path = \"../../entrypoints/interface\" }",
        "[dev-dependencies]\nomnius-axus-daemon = { path = \"../../entrypoints/daemon\" }",
        "[build-dependencies]\nomnius-axus-interface = { path = \"../../entrypoints/interface\" }",
        "[target.'cfg(unix)'.dependencies]\nomnius-axus-daemon = { path = \"../../entrypoints/daemon\" }",
    ] {
        let found = DependencyChecker::check_engine_manifest(&manifest(dependencies)).unwrap();
        assert_eq!(found.len(), 1, "{dependencies}");
    }
    assert!(DependencyChecker::check_engine_manifest(&manifest("[dependencies]\ntokio = \"1\"")).unwrap().is_empty());
}

#[test]
fn valid_direct_service_calls_and_use_cases_pass() {
    let interface = "use omnius_axus_interface::models;\nuse omnius_axus_engine::service::PublicationService;\nasync fn handler(service: &PublicationService) -> models::Publication { todo!() }";
    let usecase = "use omnius_axus_engine::service::{LibraryService, PublicationService};\nuse crate::state::DaemonState;\nasync fn publish(state: &DaemonState) {}";
    let engine = "use crate::model::Publication;\nuse tokio::sync::Mutex;\nfn f() -> Publication { todo!() }";
    assert!(
        Fixture::rules(&[
            (DAEMON_CRATE, "interface/features/publications.rs", interface),
            (DAEMON_CRATE, "usecase/publish.rs", usecase),
            (DAEMON_CRATE, "state.rs", "use crate::interface::server::ApiServer;"),
            (ENGINE_CRATE, "service/publication.rs", engine),
        ])
        .is_empty()
    );
}

#[test]
fn the_production_tree_follows_the_dependency_rules() {
    let root = Fixture::workspace_root();
    let mut units = Fixture::read_sources(&root.join("entrypoints/daemon/src"), DAEMON_CRATE);
    units.extend(Fixture::read_sources(&root.join("modules/engine/src"), ENGINE_CRATE));
    assert!(
        units.iter().any(|unit| unit.path == "interface/server.rs"),
        "the daemon interface is where the check expects it"
    );
    let violations = DependencyChecker::check_sources(&Fixture::specs(), &units).expect("the production tree parses");
    assert!(
        violations.is_empty(),
        "dependency violations:\n{}",
        violations.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")
    );

    let manifest = std::fs::read_to_string(root.join("modules/engine/Cargo.toml")).unwrap();
    assert!(DependencyChecker::check_engine_manifest(&manifest).unwrap().is_empty());
}
