//! PostgreSQL-only SQLx surface. Avoids the facade's optional SQLite dependency,
//! which conflicts with the SQLite version used by the WhatsApp session store.
pub use sqlx_core::{
    error::Error, query::query, query_scalar::query_scalar, raw_sql::raw_sql,
    transaction::Transaction, types,
};
pub use sqlx_postgres as postgres;
pub use sqlx_postgres::{PgPool, Postgres};
