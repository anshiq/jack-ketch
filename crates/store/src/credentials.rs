use std::collections::HashMap;

use rusqlite::{OptionalExtension, Row, params};

use crate::{Context, Result, Store, StoreError, now};

const COLUMNS: &str = "id, project_id, name, description, environment, is_default, apps_json, fields_json, recipe_json, jar_json, capture_jar, created_at, updated_at, last_used_at, last_refresh_at, last_error";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CredentialRow {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub description: String,
    pub environment: String,
    pub is_default: bool,
    pub apps_json: String,
    pub fields_json: String,
    pub recipe_json: String,
    pub jar_json: String,
    pub capture_jar: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used_at: Option<i64>,
    pub last_refresh_at: Option<i64>,
    pub last_error: String,
}

fn credential(row: &Row<'_>) -> rusqlite::Result<CredentialRow> {
    Ok(CredentialRow {
        id: row.get(0)?,
        project_id: row.get(1)?,
        name: row.get(2)?,
        description: row.get(3)?,
        environment: row.get(4)?,
        is_default: row.get::<_, i64>(5)? != 0,
        apps_json: row.get(6)?,
        fields_json: row.get(7)?,
        recipe_json: row.get(8)?,
        jar_json: row.get(9)?,
        capture_jar: row.get::<_, i64>(10)? != 0,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
        last_used_at: row.get(13)?,
        last_refresh_at: row.get(14)?,
        last_error: row.get(15)?,
    })
}

impl Store {
    pub fn credentials(&self, project_id: &str) -> Result<Vec<CredentialRow>> {
        let db = self.db();
        let mut statement = db
            .prepare(&format!(
                "SELECT {COLUMNS} FROM credential_profiles WHERE project_id = ?1 ORDER BY is_default DESC, name COLLATE NOCASE"
            ))
            .context("list credentials")?;
        statement
            .query_map([project_id], credential)
            .context("list credentials")?
            .collect::<rusqlite::Result<_>>()
            .context("list credentials")
    }

    pub fn credential(&self, id: &str) -> Result<Option<CredentialRow>> {
        self.credential_where("id = ?1", params![id])
    }

    pub fn credential_by_name(&self, project_id: &str, name: &str) -> Result<Option<CredentialRow>> {
        self.credential_where("project_id = ?1 AND name = ?2", params![project_id, name])
    }

    pub fn default_credential(&self, project_id: &str) -> Result<Option<CredentialRow>> {
        self.credential_where("project_id = ?1 AND is_default = 1 LIMIT 1", params![project_id])
    }

    fn credential_where(&self, filter: &str, args: impl rusqlite::Params) -> Result<Option<CredentialRow>> {
        self.db()
            .query_row(&format!("SELECT {COLUMNS} FROM credential_profiles WHERE {filter}"), args, credential)
            .optional()
            .context("get credential")
    }

    pub fn put_credential(&self, row: &mut CredentialRow) -> Result<()> {
        let now = now();
        if row.created_at == 0 {
            row.created_at = now;
        }
        row.updated_at = now;
        let mut db = self.db();
        let tx = db.transaction().context("put credential")?;
        if row.is_default {
            tx.execute("UPDATE credential_profiles SET is_default = 0 WHERE project_id = ?1 AND id <> ?2", params![row.project_id, row.id])
                .context("clear default credential")?;
        }
        let clash: Option<String> = tx
            .query_row(
                "SELECT id FROM credential_profiles WHERE project_id = ?1 AND name = ?2 AND id <> ?3",
                params![row.project_id, row.name, row.id],
                |r| r.get(0),
            )
            .optional()
            .context("check credential name")?;
        if clash.is_some() {
            return Err(StoreError::Conflict(format!("a profile named {:?} already exists in this project", row.name)));
        }
        tx.execute(
            &format!(
                "INSERT INTO credential_profiles ({COLUMNS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
                 ON CONFLICT(id) DO UPDATE SET name=excluded.name, description=excluded.description, environment=excluded.environment,
                   is_default=excluded.is_default, apps_json=excluded.apps_json, fields_json=excluded.fields_json, recipe_json=excluded.recipe_json,
                   jar_json=excluded.jar_json, capture_jar=excluded.capture_jar, updated_at=excluded.updated_at, last_error=excluded.last_error"
            ),
            params![
                row.id,
                row.project_id,
                row.name,
                row.description,
                row.environment,
                i64::from(row.is_default),
                row.apps_json,
                row.fields_json,
                row.recipe_json,
                row.jar_json,
                i64::from(row.capture_jar),
                row.created_at,
                row.updated_at,
                row.last_used_at,
                row.last_refresh_at,
                row.last_error
            ],
        )
        .context("put credential")?;
        tx.commit().context("put credential commit")
    }

    pub fn delete_credential(&self, id: &str) -> Result<()> {
        match self.db().execute("DELETE FROM credential_profiles WHERE id = ?1", [id]).context("delete credential")? {
            0 => Err(StoreError::NotFound("credential profile")),
            _ => Ok(()),
        }
    }

    pub fn touch_credential(&self, id: &str) -> Result<()> {
        self.db()
            .execute("UPDATE credential_profiles SET last_used_at = ?1 WHERE id = ?2", params![now(), id])
            .context("touch credential")?;
        Ok(())
    }

    pub fn update_credential_state(&self, id: &str, fields_json: &str, jar_json: &str, last_error: &str, refreshed: bool) -> Result<()> {
        let now = now();
        let db = self.db();
        if refreshed {
            db.execute(
                "UPDATE credential_profiles SET fields_json = ?1, jar_json = ?2, last_error = ?3, last_refresh_at = ?4, updated_at = ?4 WHERE id = ?5",
                params![fields_json, jar_json, last_error, now, id],
            )
        } else {
            db.execute(
                "UPDATE credential_profiles SET fields_json = ?1, jar_json = ?2, last_error = ?3, updated_at = ?4 WHERE id = ?5",
                params![fields_json, jar_json, last_error, now, id],
            )
        }
        .context("update credential state")?;
        Ok(())
    }

    pub fn set_credential_error(&self, id: &str, last_error: &str) -> Result<()> {
        self.db()
            .execute("UPDATE credential_profiles SET last_error = ?1 WHERE id = ?2", params![last_error, id])
            .context("set credential error")?;
        Ok(())
    }

    pub fn move_credentials(&self, from_project: &str, to_project: &str, rename: &HashMap<String, String>) -> Result<(usize, usize)> {
        let mut db = self.db();
        let tx = db.transaction().context("move credentials")?;
        let items: Vec<(String, String, bool, String)> = {
            let mut statement = tx
                .prepare("SELECT id, name, is_default, apps_json FROM credential_profiles WHERE project_id = ?1")
                .context("move credentials")?;
            statement
                .query_map([from_project], |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)? != 0, row.get(3)?)))
                .context("move credentials")?
                .collect::<rusqlite::Result<_>>()
                .context("move credentials")?
        };
        let mut has_default: bool = tx
            .query_row("SELECT COUNT(*) FROM credential_profiles WHERE project_id = ?1 AND is_default = 1", [to_project], |row| {
                row.get::<_, i64>(0)
            })
            .context("move credentials")?
            > 0;
        let (mut moved, mut skipped) = (0, 0);
        for (id, name, was_default, apps) in items {
            let clash: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM credential_profiles WHERE project_id = ?1 AND name = ?2",
                    params![to_project, name],
                    |row| row.get(0),
                )
                .context("move credentials")?;
            if clash > 0 {
                skipped += 1;
                continue;
            }
            let make_default = was_default && !has_default;
            has_default |= make_default;
            tx.execute(
                "UPDATE credential_profiles SET project_id = ?1, is_default = ?2, apps_json = ?3, updated_at = ?4 WHERE id = ?5",
                params![to_project, i64::from(make_default), rename_apps(&apps, rename), now(), id],
            )
            .context("move credentials")?;
            moved += 1;
        }
        tx.commit().context("move credentials commit")?;
        Ok((moved, skipped))
    }
}

fn rename_apps(raw: &str, rename: &HashMap<String, String>) -> String {
    if rename.is_empty() || raw.is_empty() {
        return raw.to_owned();
    }
    let Ok(names) = serde_json::from_str::<Vec<String>>(raw) else { return raw.to_owned() };
    let renamed: Vec<String> = names.into_iter().map(|name| rename.get(&name).cloned().unwrap_or(name)).collect();
    serde_json::to_string(&renamed).unwrap_or_else(|_| raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::rename_apps;
    use std::collections::HashMap;

    #[test]
    fn renames_listed_apps_only() {
        let rename = HashMap::from([("api".to_owned(), "backend".to_owned())]);
        assert_eq!(rename_apps(r#"["api","web"]"#, &rename), r#"["backend","web"]"#);
        assert_eq!(rename_apps("not json", &rename), "not json");
        assert_eq!(rename_apps(r#"["api"]"#, &HashMap::new()), r#"["api"]"#);
    }
}
