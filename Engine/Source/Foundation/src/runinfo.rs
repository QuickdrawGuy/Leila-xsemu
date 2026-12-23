use std::sync::Mutex;

static FACTS: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());

pub fn set(key: &'static str, value: impl Into<String>) {
    let value = value.into();
    let mut facts = FACTS.lock().unwrap_or_else(|e| e.into_inner());
    match facts.iter_mut().find(|(k, _)| *k == key) {
        Some(fact) => fact.1 = value,
        None => facts.push((key, value)),
    }
}

pub fn get(key: &str) -> Option<String> {
    let facts = match FACTS.try_lock() {
        Ok(facts) => facts,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    facts.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_fact_is_kept_and_replaced() {
        assert_eq!(super::get("runinfo-test"), None);
        super::set("runinfo-test", "a");
        super::set("runinfo-test", String::from("b"));
        assert_eq!(super::get("runinfo-test").as_deref(), Some("b"));
    }
}
