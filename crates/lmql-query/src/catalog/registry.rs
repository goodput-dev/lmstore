//! Table registry for managing available tables

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use super::table::TableSource;

/// Registry of available tables
///
/// The registry maintains a mapping from table names to their sources.
/// Built-in tables (spans, traces) are always available.
#[derive(Clone)]
pub struct TableRegistry {
    /// User-registered tables
    tables: Arc<RwLock<HashMap<String, TableSource>>>,
}

impl Default for TableRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl TableRegistry {
    /// Create a new empty registry
    pub fn new() -> Self {
        Self {
            tables: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Register a table with the given name
    pub fn register(&self, name: impl Into<String>, source: TableSource) {
        let mut tables = self.tables.write().unwrap();
        tables.insert(name.into().to_lowercase(), source);
    }

    /// Unregister a table
    pub fn unregister(&self, name: &str) {
        let mut tables = self.tables.write().unwrap();
        tables.remove(&name.to_lowercase());
    }

    /// Look up a table by name
    ///
    /// Returns the table source if found. Built-in tables (spans, traces)
    /// are always available even if not explicitly registered.
    pub fn get(&self, name: &str) -> Option<TableSource> {
        let lower_name = name.to_lowercase();

        // Check built-in tables first
        match lower_name.as_str() {
            "spans" => return Some(TableSource::Spans),
            "traces" => return Some(TableSource::Traces),
            _ => {}
        }

        // Check registered tables
        let tables = self.tables.read().unwrap();
        tables.get(&lower_name).cloned()
    }

    /// Check if a table exists
    pub fn exists(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// List all registered table names (excluding built-ins)
    pub fn list_registered(&self) -> Vec<String> {
        let tables = self.tables.read().unwrap();
        tables.keys().cloned().collect()
    }

    /// List all available table names (including built-ins)
    pub fn list_all(&self) -> Vec<String> {
        let mut names = vec!["spans".to_string(), "traces".to_string()];
        names.extend(self.list_registered());
        names
    }

    /// Clear all registered tables (keeps built-ins)
    pub fn clear(&self) {
        let mut tables = self.tables.write().unwrap();
        tables.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_builtin_tables() {
        let registry = TableRegistry::new();

        // Built-in tables should always exist
        assert!(registry.exists("spans"));
        assert!(registry.exists("traces"));
        assert!(registry.exists("SPANS")); // case-insensitive
        assert!(registry.exists("Traces"));

        // Non-existent table
        assert!(!registry.exists("users"));
    }

    #[test]
    fn test_register_table() {
        let registry = TableRegistry::new();

        // Register a CSV table
        registry.register("users", TableSource::csv("/data/users.csv"));

        assert!(registry.exists("users"));
        assert!(registry.exists("USERS")); // case-insensitive

        // Check the source
        let source = registry.get("users").unwrap();
        assert!(matches!(source, TableSource::CsvFile { .. }));
    }

    #[test]
    fn test_unregister_table() {
        let registry = TableRegistry::new();
        registry.register("users", TableSource::csv("/data/users.csv"));

        assert!(registry.exists("users"));

        registry.unregister("users");
        assert!(!registry.exists("users"));
    }

    #[test]
    fn test_list_tables() {
        let registry = TableRegistry::new();
        registry.register("users", TableSource::csv("/data/users.csv"));
        registry.register("products", TableSource::parquet("/data/products.parquet"));
        registry.register("segments", TableSource::vortex("/data/seg.vortex"));

        let registered = registry.list_registered();
        assert_eq!(registered.len(), 3);

        let all = registry.list_all();
        assert_eq!(all.len(), 5); // spans, traces, users, products, segments
        assert!(all.contains(&"spans".to_string()));
        assert!(all.contains(&"traces".to_string()));
    }
}
