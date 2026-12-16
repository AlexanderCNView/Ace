//! PostgreSQL driver (phase 7).

mod connection;
mod decode;
mod driver;
mod queries;

pub use connection::PostgresConnection;
pub use driver::PostgresDriver;
pub use queries::{
    DEFAULT_SCHEMA, LIST_OBJECTS_SQL, LIST_ROUTINES_SQL, LIST_SCHEMAS_SQL, PROCESS_LIST_SQL, TABLE_COLUMNS_SQL,
    TABLE_KEY_CONSTRAINTS_SQL,
};

use ace_driver::Driver;
use std::sync::Arc;

pub fn driver() -> Arc<dyn Driver> {
    Arc::new(PostgresDriver::new())
}
