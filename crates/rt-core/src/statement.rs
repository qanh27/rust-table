//! What a session runs: one statement of its engine's family.

use crate::document::MongoCommand;
use crate::value::Value;

/// One statement, of one family. A session refuses another family's.
#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    /// SQL built in rt-sql, its values bound.
    Sql { text: String, params: Vec<Value> },
    /// A MongoDB database command built in rt-nosql.
    Mongo(MongoCommand),
}

impl Statement {
    pub fn sql(text: impl Into<String>, params: Vec<Value>) -> Statement {
        Statement::Sql {
            text: text.into(),
            params,
        }
    }

    /// As the query log and the history show it: for MongoDB, with its
    /// values as `?` ([`MongoCommand::logged`]).
    pub fn text(&self) -> String {
        match self {
            Statement::Sql { text, .. } => text.clone(),
            Statement::Mongo(c) => c.logged().0,
        }
    }
}
