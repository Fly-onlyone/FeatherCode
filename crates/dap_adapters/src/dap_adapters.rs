mod codelldb;
mod gdb;
mod go;
mod javascript;
mod python;

#[cfg(test)]
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use codelldb::CodeLldbDebugAdapter;
use dap::{
    DapRegistry,
    adapters::{
        self, AdapterVersion, DapDelegate, DebugAdapter, DebugAdapterBinary, DebugAdapterName,
    },
    configure_tcp_connection,
};
use gdb::GdbDebugAdapter;
use go::GoDebugAdapter;
use gpui::{App, BorrowAppContext};
use javascript::JsDebugAdapter;
use python::PythonDebugAdapter;
use serde_json::json;
use task::{DebugScenario, ZedDebugConfig};

pub fn init(cx: &mut App) {
    cx.update_default_global(|registry: &mut DapRegistry, _cx| {
        registry.add_adapter(Arc::from(CodeLldbDebugAdapter::default()));
        registry.add_adapter(Arc::from(PythonDebugAdapter::default()));
        registry.add_adapter(Arc::from(JsDebugAdapter::default()));
        registry.add_adapter(Arc::from(GoDebugAdapter::default()));
        registry.add_adapter(Arc::from(GdbDebugAdapter));

        #[cfg(any(test, feature = "test-support"))]
        {
            registry.add_adapter(Arc::from(dap::FakeAdapter {}));
        }
    })
}

#[cfg(test)]
mod test_mocks {
    use super::*;

    pub(crate) struct MockDelegate {
        worktree_root: PathBuf,
        fs: Option<Arc<dyn fs::Fs>>,
        http_client: Option<Arc<dyn http_client::HttpClient>>,
        console: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl MockDelegate {
        pub(crate) fn new() -> Arc<dyn adapters::DapDelegate> {
            Arc::new(Self {
                worktree_root: PathBuf::from("/tmp/test"),
                fs: None,
                http_client: None,
                console: Default::default(),
            })
        }

        /// Returns the delegate and what it writes to the debug console.
        pub(crate) fn with(
            fs: Arc<dyn fs::Fs>,
            http_client: Arc<dyn http_client::HttpClient>,
        ) -> (
            Arc<dyn adapters::DapDelegate>,
            Arc<std::sync::Mutex<Vec<String>>>,
        ) {
            let console: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
            let delegate: Arc<dyn adapters::DapDelegate> = Arc::new(Self {
                worktree_root: PathBuf::from("/tmp/test"),
                fs: Some(fs),
                http_client: Some(http_client),
                console: console.clone(),
            });
            (delegate, console)
        }
    }

    #[async_trait::async_trait]
    impl adapters::DapDelegate for MockDelegate {
        fn worktree_id(&self) -> settings::WorktreeId {
            settings::WorktreeId::from_usize(0)
        }

        fn worktree_root_path(&self) -> &std::path::Path {
            &self.worktree_root
        }

        fn http_client(&self) -> Arc<dyn http_client::HttpClient> {
            self.http_client.clone().expect("this test has no network")
        }

        fn managed_resources(&self) -> gpui::Entity<managed_resources::ManagedResourceStore> {
            unimplemented!("Not needed for tests")
        }

        fn toolchain_store(&self) -> Arc<dyn language::LanguageToolchainStore> {
            unimplemented!("Not needed for tests")
        }

        fn fs(&self) -> Arc<dyn fs::Fs> {
            self.fs.clone().expect("this test has no file system")
        }

        fn output_to_console(&self, message: String) {
            self.console.lock().unwrap().push(message);
        }

        async fn which(&self, _command: &std::ffi::OsStr) -> Option<PathBuf> {
            None
        }

        async fn read_text_file(&self, _path: &util::rel_path::RelPath) -> Result<String> {
            Ok(String::new())
        }

        async fn shell_env(&self) -> collections::HashMap<String, String> {
            collections::HashMap::default()
        }

        fn is_headless(&self) -> bool {
            false
        }
    }
}
