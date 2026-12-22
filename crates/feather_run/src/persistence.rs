//! What Feather remembers of run configurations for one user: the selected one of each project, and
//! the temporary ones. It is a table of Feather's own, so no file of the project changes.

use db::{
    query,
    sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};

pub(crate) struct RunConfigurationsDb(ThreadSafeConnection);

impl Domain for RunConfigurationsDb {
    const NAME: &str = stringify!(RunConfigurationsDb);
    const MIGRATIONS: &[&str] = &[sql!(
        CREATE TABLE run_configuration_selections(
            root TEXT PRIMARY KEY,
            place TEXT NOT NULL,
            type_id TEXT NOT NULL,
            name TEXT NOT NULL,
            selected_at INTEGER NOT NULL
        ) STRICT;
        CREATE TABLE temporary_run_configurations(
            root TEXT NOT NULL,
            type_id TEXT NOT NULL,
            name TEXT NOT NULL,
            xml TEXT NOT NULL,
            used_at INTEGER NOT NULL,
            PRIMARY KEY(root, type_id, name)
        ) STRICT;
    )];
}

db::static_connection!(RunConfigurationsDb, []);

impl RunConfigurationsDb {
    query! {
        pub fn selection(root: String) -> Result<Option<(String, String, String, i64)>> {
            SELECT place, type_id, name, selected_at
            FROM run_configuration_selections
            WHERE root = ?
        }
    }

    query! {
        pub async fn save_selection(
            root: String,
            place: String,
            type_id: String,
            name: String
        ) -> Result<()> {
            INSERT OR REPLACE INTO run_configuration_selections
                (root, place, type_id, name, selected_at)
            VALUES
                (?1, ?2, ?3, ?4,
                (SELECT 1 + COALESCE(MAX(selected_at), 0) FROM run_configuration_selections))
        }
    }

    query! {
        pub fn temporary_configurations(root: String) -> Result<Vec<String>> {
            SELECT xml
            FROM temporary_run_configurations
            WHERE root = ?
            ORDER BY used_at DESC
        }
    }

    query! {
        pub async fn save_temporary_configuration(
            root: String,
            type_id: String,
            name: String,
            xml: String
        ) -> Result<()> {
            INSERT OR REPLACE INTO temporary_run_configurations
                (root, type_id, name, xml, used_at)
            VALUES
                (?1, ?2, ?3, ?4,
                (SELECT 1 + COALESCE(MAX(used_at), 0) FROM temporary_run_configurations))
        }
    }

    query! {
        pub async fn delete_temporary_configuration(
            root: String,
            type_id: String,
            name: String
        ) -> Result<()> {
            DELETE FROM temporary_run_configurations
            WHERE root = ?1 AND type_id = ?2 AND name = ?3
        }
    }
}
