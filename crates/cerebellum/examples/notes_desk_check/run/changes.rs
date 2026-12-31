use cerebellum::desk_probe::notes_change_for_probe as change_for_probe;

use super::*;

pub(super) const CREATE: &str = "Changes: create and prove the escaped text";
pub(super) const APPEND: &str = "Changes: add a line and prove the saved text";
pub(super) const EDIT: &str = "Changes: replace one passage and prove the saved text";
pub(super) const DELETE: &str = "Changes: delete and prove the note is gone from the folder";

impl Kit {
    pub(super) fn measure_changes(&mut self, report: &mut Report) -> Result<(), Failed> {
        self.guard()?;
        let folders = choices_for_probe().unwrap_or_default();
        let mut own = folders.iter().filter(|row| row.1 == self.nonce);
        let (Some((folder, _, _)), None) = (own.next(), own.next()) else {
            report.result(CREATE, false, "the fixture folder wasn't uniquely offered");
            return Ok(());
        };
        let title = format!("{}-through-ability", self.nonce);
        let created = change_for_probe(
            "notes.create",
            json!({
                "folder":folder, "fields":{"title":title,"body":"& < > \" '"},
            }),
            folder,
        );
        report_change(report, CREATE, &created);
        let Some(id) = created
            .as_ref()
            .ok()
            .and_then(|value| value["result"]["id"].as_str())
        else {
            return Ok(());
        };
        self.notes.push(id.into());
        self.record("note", id)?;
        let read = || read_for_probe("notes.get", json!({"id":id}), &[folder]).ok();
        let Some(revision) =
            read().and_then(|reply| reply["item"]["revision"].as_str().map(str::to_owned))
        else {
            report.result(APPEND, false, "the new note couldn't be read");
            return Ok(());
        };
        self.guard()?;
        let added = change_for_probe(
            "notes.append",
            json!({
                "folder":folder,"id":id,"revision":revision,"text":"the first addition",
            }),
            folder,
        );
        report_change(report, APPEND, &added);
        let revision = added
            .as_ref()
            .ok()
            .and_then(|reply| reply["result"]["revision"].as_str());
        let Some(revision) = revision else {
            return Ok(());
        };
        self.guard()?;
        let edited = change_for_probe(
            "notes.edit",
            json!({
                "folder":folder,"id":id,"revision":revision,"old_text":"first","new_text":"only",
            }),
            folder,
        );
        report_change(report, EDIT, &edited);
        let revision = edited
            .as_ref()
            .ok()
            .and_then(|reply| reply["result"]["revision"].as_str());
        let Some(revision) = revision else {
            return Ok(());
        };
        self.guard()?;
        self.issued_delete.push(id.into());
        self.record("delete-issued", id)?;
        let deleted = change_for_probe(
            "notes.delete",
            json!({"folder":folder,"id":id,"revision":revision}),
            folder,
        );
        if report_change(report, DELETE, &deleted) {
            self.deleted.push(id.into());
            self.record("deleted", id)?;
        }
        Ok(())
    }
}

fn report_change(report: &mut Report, row: &'static str, reply: &Result<Value, String>) -> bool {
    let status = reply
        .as_ref()
        .map(|value| value["result"]["status"].as_str().unwrap_or("no status"));
    let done = status == Ok("done");
    report.result(row, done, format!("change reply: {status:?}"));
    done
}
