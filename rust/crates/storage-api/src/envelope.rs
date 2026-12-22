//! The transport envelopes: `POST /cmd/<name>` and `POST /batch`.

use serde::{Deserialize, Serialize};

use crate::command::{CommandName, Owner};
use crate::error::{ErrorCode, StoragedError};
use crate::lease::{Fence, Scope};

/// `POST /cmd/<name>` body.
///
/// Unfenced commands omit `scope` and `fence`; sending them anyway is an
/// [`ErrorCode::UnexpectedFence`], so a client cannot believe it wrote under a lease.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CmdRequest {
    /// The lease scope, present exactly when the command requires one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The fence, present exactly when the command requires one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<Fence>,
    /// The command's own arguments; `{}` when the command takes none.
    #[serde(default)]
    pub args: serde_json::Value,
}

impl CmdRequest {
    /// Builds an unfenced request.
    #[must_use]
    pub fn unfenced(args: serde_json::Value) -> Self {
        Self {
            scope: None,
            fence: None,
            args,
        }
    }

    /// Builds a fenced request.
    #[must_use]
    pub fn fenced(scope: Scope, fence: Fence, args: serde_json::Value) -> Self {
        Self {
            scope: Some(scope.into_string()),
            fence: Some(fence),
            args,
        }
    }

    /// Checks this request against the command's lease requirement.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::FenceRequired`], [`ErrorCode::ScopeRequired`] or
    /// [`ErrorCode::UnexpectedFence`].
    pub fn validate_lease(&self, command: CommandName) -> Result<(), StoragedError> {
        let requires = command.requires_lease();
        if requires && self.scope.is_none() {
            return Err(StoragedError::new(
                ErrorCode::ScopeRequired,
                format!(
                    "`{}` is a scoped command: `scope` is required (03 section 4.1)",
                    command.as_str()
                ),
            ));
        }
        if requires && self.fence.is_none() {
            return Err(StoragedError::new(
                ErrorCode::FenceRequired,
                format!(
                    "`{}` is a scoped command: `fence` is required (03 section 4.1)",
                    command.as_str()
                ),
            )
            .with_hint("acquire a lease first; a missing fence is never defaulted to 0"));
        }
        if !requires && (self.scope.is_some() || self.fence.is_some()) {
            return Err(StoragedError::new(
                ErrorCode::UnexpectedFence,
                format!(
                    "`{}` does not take a lease, but the request carried scope/fence",
                    command.as_str()
                ),
            ));
        }
        Ok(())
    }

    /// The scope as a typed [`Scope`], when present.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::InvalidScope`] when the string is not a legal scope.
    pub fn typed_scope(&self) -> Result<Option<Scope>, StoragedError> {
        self.scope.as_deref().map(Scope::parse).transpose()
    }
}

/// One entry of a `POST /batch` body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchEntry {
    /// The command name.
    pub name: String,
    /// Lease scope (§4.1), required for scoped commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Fence (§4.1), required for scoped commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<Fence>,
    /// The command's arguments.
    #[serde(default)]
    pub args: serde_json::Value,
}

impl BatchEntry {
    /// The resolved command name.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::UnknownCommand`] for a name outside the registry.
    pub fn command(&self) -> Result<CommandName, StoragedError> {
        CommandName::parse(&self.name)
    }

    /// The lease fields as a [`CmdRequest`], so one validator serves both shapes.
    #[must_use]
    pub fn as_request(&self) -> CmdRequest {
        CmdRequest {
            scope: self.scope.clone(),
            fence: self.fence,
            args: self.args.clone(),
        }
    }
}

/// `POST /batch` body: an array of commands in one transaction.
///
/// The wire form is the bare JSON array.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BatchRequest {
    /// The entries, in execution order.
    pub entries: Vec<BatchEntry>,
}

impl BatchRequest {
    /// Builds a batch from entries.
    #[must_use]
    pub fn new(entries: Vec<BatchEntry>) -> Self {
        Self { entries }
    }

    /// The number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the batch is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The single owner shared by every entry, or an error.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::UnknownCommand`], or [`ErrorCode::MixedOwnerBatch`] when two
    /// owners appear.
    pub fn owner(&self) -> Result<Owner, StoragedError> {
        let mut owner: Option<Owner> = None;
        for entry in &self.entries {
            let command = entry.command()?;
            match owner {
                None => owner = Some(command.owner()),
                Some(existing) if existing == command.owner() => {}
                Some(existing) => {
                    return Err(StoragedError::new(
                        ErrorCode::MixedOwnerBatch,
                        format!(
                            "batch mixes owners `{existing}` and `{}` (`{}`); one transaction may only \
                             write one column group (ADR-006)",
                            command.owner(),
                            command.as_str()
                        ),
                    ));
                }
            }
        }
        Ok(owner.unwrap_or("storaged"))
    }
}

/// One row's outcome inside a command's response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowEffect {
    /// The row did not exist and was inserted.
    Inserted,
    /// The row existed and was updated.
    Updated,
    /// The row was deleted.
    Deleted,
    /// Nothing changed (e.g. an idempotent insert, or an absent id).
    Unchanged,
}

impl RowEffect {
    /// The wire form, matching the serde representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RowEffect::Inserted => "inserted",
            RowEffect::Updated => "updated",
            RowEffect::Deleted => "deleted",
            RowEffect::Unchanged => "unchanged",
        }
    }
}

/// `POST /cmd/<name>` and each `POST /batch` entry response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CmdResponse {
    /// The command that ran.
    pub name: String,
    /// The command's result payload.
    pub result: serde_json::Value,
    /// Rows touched, when the command can report it cheaply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// The fence the write ran under, echoed so a client can detect a lease that
    /// changed between two commands of its own sequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<Fence>,
}

impl CmdResponse {
    /// A response with no row count and no fence (the unfenced commands).
    #[must_use]
    pub fn new(name: CommandName, result: serde_json::Value) -> Self {
        Self {
            name: name.as_str().to_owned(),
            result,
            rows: None,
            fence: None,
        }
    }

    /// Attaches a row count.
    #[must_use]
    pub fn with_rows(mut self, rows: u64) -> Self {
        self.rows = Some(rows);
        self
    }

    /// Attaches the fence the write ran under.
    #[must_use]
    pub fn with_fence(mut self, fence: Fence) -> Self {
        self.fence = Some(fence);
        self
    }

    /// Attaches the fence when there is one.
    ///
    #[must_use]
    pub fn with_optional_fence(mut self, fence: Option<Fence>) -> Self {
        self.fence = fence;
        self
    }
}
