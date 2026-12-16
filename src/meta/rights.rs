//! Roles, object rights and users (1C "Роли", "Права", "Пользователи").
//!
//! A [`Role`] grants [`Right`]s on metadata objects (and global rights such as
//! administration). A [`User`] gets rights through the roles assigned to it;
//! [`RightsManager`] stores roles and users and answers effective-rights
//! questions the way a session does:
//!
//! * rights of all roles are united;
//! * [`Right::Administration`] grants every right on every object;
//! * disabled and unknown users have no rights;
//! * names are matched case-insensitively (1C identifiers).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Object/global right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Right {
    Read,
    Insert,
    Update,
    Delete,
    Post,
    /// Administrative right: grants every other right.
    Administration,
}

impl Right {
    pub fn all() -> [Right; 6] {
        [
            Right::Read,
            Right::Insert,
            Right::Update,
            Right::Delete,
            Right::Post,
            Right::Administration,
        ]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Right::Read => "Read",
            Right::Insert => "Insert",
            Right::Update => "Update",
            Right::Delete => "Delete",
            Right::Post => "Post",
            Right::Administration => "Administration",
        }
    }
}

impl fmt::Display for Right {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A named set of rights.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Role {
    pub name: String,
    /// Metadata object name -> granted rights.
    pub objects: BTreeMap<String, BTreeSet<Right>>,
    /// Rights not tied to one object (administration, sessions, ...).
    pub global: BTreeSet<Right>,
}

impl Role {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            objects: BTreeMap::new(),
            global: BTreeSet::new(),
        }
    }

    pub fn grant_object(&mut self, object: impl Into<String>, right: Right) -> &mut Self {
        self.objects.entry(object.into()).or_default().insert(right);
        self
    }

    pub fn revoke_object(&mut self, object: &str, right: Right) -> bool {
        let Some(rights) = self.objects.get_mut(object) else {
            return false;
        };
        let removed = rights.remove(&right);
        if rights.is_empty() {
            self.objects.remove(object);
        }
        removed
    }

    pub fn grant(&mut self, right: Right) -> &mut Self {
        self.global.insert(right);
        self
    }

    /// `true` when this role alone allows `right` on `object`.
    pub fn has_object_right(&self, object: &str, right: Right) -> bool {
        if self.global.contains(&Right::Administration) {
            return true;
        }
        if self.global.contains(&right) {
            return true;
        }
        self.object_rights(object)
            .map(|rights| rights.contains(&right))
            .unwrap_or(false)
    }

    fn object_rights(&self, object: &str) -> Option<&BTreeSet<Right>> {
        self.objects.get(object).or_else(|| {
            let wanted = object.to_lowercase();
            self.objects
                .iter()
                .find(|(name, _)| name.to_lowercase() == wanted)
                .map(|(_, rights)| rights)
        })
    }
}

/// A user of the infobase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub full_name: String,
    /// Assigned role names.
    pub roles: Vec<String>,
    pub disabled: bool,
}

impl User {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            full_name: String::new(),
            roles: Vec::new(),
            disabled: false,
        }
    }

    pub fn with_full_name(mut self, full_name: impl Into<String>) -> Self {
        self.full_name = full_name.into();
        self
    }

    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        self.roles.push(role.into());
        self
    }

    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }
}

/// Role/user management error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RightsError {
    EmptyName(&'static str),
    DuplicateRole(String),
    DuplicateUser(String),
    UnknownRole(String),
}

impl fmt::Display for RightsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RightsError::EmptyName(kind) => write!(f, "{} name must not be empty", kind),
            RightsError::DuplicateRole(name) => write!(f, "duplicate role '{}'", name),
            RightsError::DuplicateUser(name) => write!(f, "duplicate user '{}'", name),
            RightsError::UnknownRole(name) => write!(f, "unknown role '{}'", name),
        }
    }
}

impl std::error::Error for RightsError {}

/// Roles and users of an infobase, with case-insensitive name lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RightsManager {
    /// Normalized name -> role.
    roles: BTreeMap<String, Role>,
    /// Normalized name -> user.
    users: BTreeMap<String, User>,
}

impl RightsManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_role(&mut self, role: Role) -> Result<(), RightsError> {
        if role.name.trim().is_empty() {
            return Err(RightsError::EmptyName("role"));
        }
        let key = role.name.to_lowercase();
        if self.roles.contains_key(&key) {
            return Err(RightsError::DuplicateRole(role.name));
        }
        self.roles.insert(key, role);
        Ok(())
    }

    pub fn remove_role(&mut self, name: &str) -> Option<Role> {
        self.roles.remove(&name.to_lowercase())
    }

    pub fn role(&self, name: &str) -> Option<&Role> {
        self.roles.get(&name.to_lowercase())
    }

    pub fn role_mut(&mut self, name: &str) -> Option<&mut Role> {
        self.roles.get_mut(&name.to_lowercase())
    }

    pub fn role_names(&self) -> Vec<&str> {
        self.roles.values().map(|r| r.name.as_str()).collect()
    }

    pub fn add_user(&mut self, user: User) -> Result<(), RightsError> {
        if user.name.trim().is_empty() {
            return Err(RightsError::EmptyName("user"));
        }
        let key = user.name.to_lowercase();
        if self.users.contains_key(&key) {
            return Err(RightsError::DuplicateUser(user.name));
        }
        for role in &user.roles {
            if self.role(role).is_none() {
                return Err(RightsError::UnknownRole(role.clone()));
            }
        }
        self.users.insert(key, user);
        Ok(())
    }

    pub fn remove_user(&mut self, name: &str) -> Option<User> {
        self.users.remove(&name.to_lowercase())
    }

    pub fn user(&self, name: &str) -> Option<&User> {
        self.users.get(&name.to_lowercase())
    }

    pub fn user_mut(&mut self, name: &str) -> Option<&mut User> {
        self.users.get_mut(&name.to_lowercase())
    }

    pub fn user_names(&self) -> Vec<&str> {
        self.users.values().map(|u| u.name.as_str()).collect()
    }

    /// Rights of a user on one object from every assigned role.
    pub fn effective_rights(&self, user: &str, object: &str) -> BTreeSet<Right> {
        let mut rights = BTreeSet::new();
        let Some(user) = self.user(user) else {
            return rights;
        };
        if user.disabled {
            return rights;
        }
        for role_name in &user.roles {
            let Some(role) = self.role(role_name) else {
                continue;
            };
            for right in Right::all() {
                if role.has_object_right(object, right) {
                    rights.insert(right);
                }
            }
        }
        rights
    }

    /// `true` when the user may perform `right` on `object`.
    pub fn has_right(&self, user: &str, object: &str, right: Right) -> bool {
        self.effective_rights(user, object).contains(&right)
    }

    /// Global rights (not tied to an object) of a user.
    pub fn global_rights(&self, user: &str) -> BTreeSet<Right> {
        let mut rights = BTreeSet::new();
        let Some(user) = self.user(user) else {
            return rights;
        };
        if user.disabled {
            return rights;
        }
        for role_name in &user.roles {
            if let Some(role) = self.role(role_name) {
                rights.extend(role.global.iter().copied());
            }
        }
        if rights.contains(&Right::Administration) {
            rights.extend(Right::all());
        }
        rights
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> RightsManager {
        let mut manager = RightsManager::new();

        let mut reader = Role::new("Чтение");
        reader.grant_object("Номенклатура", Right::Read);

        let mut editor = Role::new("Редактирование");
        editor.grant_object("Номенклатура", Right::Update);
        editor.grant_object("Заказы", Right::Read);
        editor.grant_object("Заказы", Right::Post);

        manager.add_role(reader).unwrap();
        manager.add_role(editor).unwrap();
        manager
            .add_user(
                User::new("Иванов")
                    .with_full_name("Иванов Иван")
                    .with_role("Чтение")
                    .with_role("Редактирование"),
            )
            .unwrap();
        manager
            .add_user(User::new("Петров").with_role("Чтение"))
            .unwrap();
        manager
    }

    #[test]
    fn rights_are_united_across_roles() {
        let manager = manager();
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Read));
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Update));
        assert!(manager.has_right("Иванов", "Заказы", Right::Post));
        assert!(!manager.has_right("Иванов", "Заказы", Right::Delete));
        assert_eq!(
            manager.effective_rights("Иванов", "Номенклатура"),
            BTreeSet::from([Right::Read, Right::Update])
        );
    }

    #[test]
    fn names_are_case_insensitive() {
        let manager = manager();
        assert!(manager.role("редактирование").is_some());
        assert!(manager.user("иВаНоВ").is_some());
        assert!(manager.has_right("иванов", "номенклатура", Right::Read));
    }

    #[test]
    fn unknown_and_disabled_users_have_no_rights() {
        let mut manager = manager();
        assert!(manager.effective_rights("Нет", "Номенклатура").is_empty());
        assert!(!manager.has_right("Петров", "Номенклатура", Right::Update));

        manager.user_mut("Петров").unwrap().disabled = true;
        assert!(manager
            .effective_rights("Петров", "Номенклатура")
            .is_empty());
        assert!(manager.global_rights("Петров").is_empty());
    }

    #[test]
    fn administration_grants_everything() {
        let mut manager = RightsManager::new();
        let mut admin = Role::new("Полные права");
        admin.grant(Right::Administration);
        manager.add_role(admin).unwrap();
        manager
            .add_user(User::new("Администратор").with_role("Полные права"))
            .unwrap();

        for right in Right::all() {
            assert!(manager.has_right("Администратор", "ЛюбойОбъект", right));
        }
        assert!(manager
            .global_rights("Администратор")
            .contains(&Right::Administration));
    }

    #[test]
    fn roles_can_be_granted_revoked_and_validated() {
        let mut manager = manager();
        let role = manager.role_mut("Чтение").unwrap();
        role.grant_object("Справочник", Right::Insert);
        assert!(role.has_object_right("Справочник", Right::Insert));
        assert!(role.revoke_object("Справочник", Right::Insert));
        assert!(!role.revoke_object("Справочник", Right::Insert));
        assert!(!role.has_object_right("Справочник", Right::Insert));

        assert_eq!(
            manager.add_role(Role::new("чтение")),
            Err(RightsError::DuplicateRole("чтение".into()))
        );
        assert_eq!(
            manager.add_role(Role::new("  ")),
            Err(RightsError::EmptyName("role"))
        );
        assert_eq!(
            manager.add_user(User::new("Сидоров").with_role("Нет такой")),
            Err(RightsError::UnknownRole("Нет такой".into()))
        );
        assert_eq!(
            manager.add_user(User::new("Иванов")),
            Err(RightsError::DuplicateUser("Иванов".into()))
        );

        assert!(manager.remove_user("Петров").is_some());
        assert!(manager.remove_user("Петров").is_none());
        assert!(manager.remove_role("Чтение").is_some());
        assert_eq!(manager.role_names(), vec!["Редактирование"]);
        assert_eq!(manager.user_names(), vec!["Иванов"]);
    }
}
