/// Writes `ToJson` and `FromJson` for a struct with named fields, from a list of each field and its key.
///
/// ```ignore
/// json_fields!(Todo { id: "id", title: "title", created_at: "createdAt" });   // both ways
/// json_fields!(ToJson for Todo { id: "id", title: "title" });                 // out alone
/// json_fields!(FromJson for TodoInput { title: "title", done: "done" });      // in alone
/// ```
///
/// Each name is a field of the struct, and a field that the list leaves out, names twice or that isn't there is a
/// compile error, as is one whose type isn't `ToJson` or `FromJson` itself. The object that goes out has every field, in
/// the list's order, and a `None` is `null`. What comes in has to be an object; each field is read with
/// `FromJson::from_field`, so an `Option` may be missing and any other field may not, and a key that isn't in the list is
/// left alone.
#[macro_export]
macro_rules! json_fields {
    (ToJson for $name:ty { $($field:ident: $key:literal),* $(,)? }) => {
        impl $crate::ToJson for $name {
            fn to_json(&self) -> $crate::Json {
                // Without `..`, so a field that the list leaves out doesn't compile.
                let Self { $($field: _),* } = self;
                $crate::Json::object()$(.with($key, $crate::ToJson::to_json(&self.$field)))*
            }
        }
    };
    (FromJson for $name:ty { $($field:ident: $key:literal),* $(,)? }) => {
        impl $crate::FromJson for $name {
            // The whole path, since the caller's module may have a `Result` of its own.
            fn from_json(json: &$crate::Json) -> ::std::result::Result<Self, $crate::JsonError> {
                if json.as_object().is_none() {
                    return ::std::result::Result::Err($crate::JsonError::new("expected an object"));
                }
                ::std::result::Result::Ok(Self { $($field: $crate::FromJson::from_field(json, $key)?),* })
            }
        }
    };
    ($name:ty { $($field:ident: $key:literal),* $(,)? }) => {
        $crate::json_fields!(ToJson for $name { $($field: $key),* });
        $crate::json_fields!(FromJson for $name { $($field: $key),* });
    };
}
