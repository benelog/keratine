/// Header fields in the order they came, with names compared case-insensitively.
///
/// A request has a few dozen fields at most, so a list beats a hash map, and needs no seed against chosen keys.
#[derive(Clone, Debug, Default)]
pub struct Headers {
    fields: Vec<(String, String)>,
}

impl Headers {
    pub fn new() -> Headers {
        Headers { fields: Vec::new() }
    }

    /// The first value of `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        for (key, value) in &self.fields {
            if key.eq_ignore_ascii_case(name) {
                return Some(value);
            }
        }
        None
    }

    /// Every value of `name`, in order.
    pub fn get_all(&self, name: &str) -> Vec<&str> {
        let mut values = Vec::new();
        for (key, value) in &self.fields {
            if key.eq_ignore_ascii_case(name) {
                values.push(value.as_str());
            }
        }
        values
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Replaces every field of `name` with this one.
    pub fn set(&mut self, name: &str, value: &str) {
        self.remove(name);
        self.fields.push((String::from(name), String::from(value)));
    }

    /// Adds a field, keeping any others of the same name, as `Set-Cookie` needs.
    pub fn add(&mut self, name: &str, value: &str) {
        self.fields.push((String::from(name), String::from(value)));
    }

    pub fn remove(&mut self, name: &str) {
        self.fields.retain(|(key, _)| !key.eq_ignore_ascii_case(name));
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, (String, String)> {
        self.fields.iter()
    }
}
