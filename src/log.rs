use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::sql;

/// How long after the last request a late statement can still come.
pub const LATEST: Duration = Duration::from_secs(5);

/// What the app was doing when a statement was sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Moment {
    #[default]
    Startup,
    ReadyCheck,
    /// Nobody was asking for anything.
    Idle,
    /// Answering this one. The first is 0.
    Request(usize),
    /// Done with the last one at that time, and idle after `LATEST`.
    After(Instant),
}

/// Statements between two points where the connection was outside a transaction.
#[derive(Clone, Debug, PartialEq)]
pub struct Transaction {
    /// When the first statement was sent.
    pub moment: Moment,
    pub statements: Vec<Statement>,
}

/// A call to another service is one too. Then `sql` is such as `POST https://api.stripe.com/v1/refunds`,
/// and the only parameter is what was sent, in JSON.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Statement {
    pub sql: String,
    /// What was sent for `$1`, `$2` and so on.
    pub parameters: Vec<String>,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Query,
    /// A call that went through, or something that was done to a file.
    Passed,
    /// A call that was answered here.
    Held,
}

impl Statement {
    /// Without its values. `None` for what a driver sends by itself.
    pub fn shape(&self) -> Option<String> {
        match self.kind {
            Kind::Query => sql::shape(&self.sql),
            Kind::Passed | Kind::Held => Some(self.sql.clone()),
        }
    }

    pub fn values(&self) -> Vec<Vec<String>> {
        match self.kind {
            Kind::Query => sql::values(&self.sql, &self.parameters),
            Kind::Passed | Kind::Held => vec![self.parameters.clone()],
        }
    }
}

/// The calls that were held back, and how often.
pub fn held(transactions: &[Transaction]) -> BTreeMap<String, usize> {
    let mut calls = BTreeMap::new();
    let sent = transactions.iter().flat_map(|done| &done.statements);
    for call in sent.filter(|sent| sent.kind == Kind::Held) {
        *calls.entry(call.sql.clone()).or_default() += 1;
    }
    calls
}

/// What an app has sent, and what it was doing by then. Every clone is the same log.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    moment: Moment,
    /// When something was sent last, by the app or to it.
    last_message: Option<Instant>,
    transactions: Vec<Transaction>,
}

impl Log {
    pub fn set_moment(&self, moment: Moment) {
        self.0.lock().unwrap().moment = moment;
    }

    /// Call this when the app sends something. Returns the moment it belongs to.
    pub fn sent(&self) -> Moment {
        let mut log = self.0.lock().unwrap();
        log.last_message = Some(Instant::now());
        match log.moment {
            Moment::After(done) if done.elapsed() > LATEST => Moment::Idle,
            moment => moment,
        }
    }

    /// Call this when the app gets an answer.
    pub fn answered(&self) {
        self.0.lock().unwrap().last_message = Some(Instant::now());
    }

    pub fn last_message(&self) -> Option<Instant> {
        self.0.lock().unwrap().last_message
    }

    pub fn add(&self, transactions: impl IntoIterator<Item = Transaction>) {
        self.0.lock().unwrap().transactions.extend(transactions);
    }

    /// The ones that finished since the last call.
    pub fn take_transactions(&self) -> Vec<Transaction> {
        std::mem::take(&mut self.0.lock().unwrap().transactions)
    }
}
