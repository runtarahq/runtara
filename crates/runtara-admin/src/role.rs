// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Built-in tenant roles.

use serde::{Deserialize, Serialize};

/// Built-in tenant roles, most- to least-privileged.
///
/// runtara never reads the role from the token: it reads it from the tenant's
/// members on every authenticated request. The wire form is the lowercase
/// variant name (`owner`, `admin`, `member`, `viewer`), as
/// `workspace_members.role` keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Admin,
    Member,
    Viewer,
}

impl Role {
    /// All roles, most- to least-privileged.
    pub const ALL: [Role; 4] = [Role::Owner, Role::Admin, Role::Member, Role::Viewer];

    /// The lowercase wire identifier (`owner`/`admin`/`member`/`viewer`),
    /// matching the serde form and `workspace_members.role`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::Member => "member",
            Role::Viewer => "viewer",
        }
    }

    /// Parse the lowercase wire identifier back into a [`Role`]; `None` for
    /// anything else.
    pub fn from_wire(s: &str) -> Option<Role> {
        Self::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// Numeric privilege rank (`Viewer = 0` .. `Owner = 3`).
    pub const fn rank(self) -> u8 {
        match self {
            Role::Viewer => 0,
            Role::Member => 1,
            Role::Admin => 2,
            Role::Owner => 3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_round_trip_and_rank_ordering() {
        for role in Role::ALL {
            assert_eq!(Role::from_wire(role.as_str()), Some(role));
        }
        assert_eq!(Role::from_wire("superuser"), None);
        assert!(Role::Owner.rank() > Role::Admin.rank());
        assert!(Role::Admin.rank() > Role::Member.rank());
        assert!(Role::Member.rank() > Role::Viewer.rank());
    }
}
