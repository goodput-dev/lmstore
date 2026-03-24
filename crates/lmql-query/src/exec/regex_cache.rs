//! Regex pattern caching for performance

use regex::Regex;
use std::cell::RefCell;
use std::collections::HashMap;

/// Thread-local cache for compiled regex patterns
thread_local! {
    static REGEX_CACHE: RefCell<HashMap<String, Result<Regex, String>>> = RefCell::new(HashMap::new());
}

/// Get or compile a regex pattern, caching the result
pub fn get_or_compile_regex(pattern: &str) -> Result<Regex, String> {
    REGEX_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();

        if let Some(result) = cache.get(pattern) {
            return result.clone();
        }

        let result = Regex::new(pattern)
            .map_err(|e| format!("invalid regex pattern '{}': {}", pattern, e));

        cache.insert(pattern.to_string(), result.clone());
        result
    })
}

/// Clear the regex cache (useful for testing)
#[allow(dead_code)]
pub fn clear_cache() {
    REGEX_CACHE.with(|cache| {
        cache.borrow_mut().clear();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_regex() {
        let result = get_or_compile_regex(r"^GET /api/.*$");
        assert!(result.is_ok());
        let re = result.unwrap();
        assert!(re.is_match("GET /api/users"));
        assert!(!re.is_match("POST /api/users"));
    }

    #[test]
    fn test_invalid_regex() {
        let result = get_or_compile_regex(r"[invalid");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("invalid regex"));
    }

    #[test]
    fn test_cache_returns_same_result() {
        clear_cache();
        let pattern = r"test\d+";

        // First call compiles
        let result1 = get_or_compile_regex(pattern);
        assert!(result1.is_ok());

        // Second call should return cached
        let result2 = get_or_compile_regex(pattern);
        assert!(result2.is_ok());
    }

    #[test]
    fn test_capture_groups() {
        let re = get_or_compile_regex(r"user_(\d+)_(\w+)").unwrap();
        let caps = re.captures("user_123_action").unwrap();
        assert_eq!(caps.get(0).unwrap().as_str(), "user_123_action");
        assert_eq!(caps.get(1).unwrap().as_str(), "123");
        assert_eq!(caps.get(2).unwrap().as_str(), "action");
    }
}
