//! Non-null GraphQL argument constructors shared by mutation registrars.

use seaography::async_graphql::dynamic::{InputValue, TypeRef};

pub fn string_argument(name: impl Into<String>) -> InputValue {
    InputValue::new(name, TypeRef::named_nn(TypeRef::STRING))
}

pub fn id_argument(name: impl Into<String>) -> InputValue {
    InputValue::new(name, TypeRef::named_nn(TypeRef::ID))
}
