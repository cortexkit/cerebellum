// The old reader refused before reading any messages if a bound id did not
// match an indexed mailbox URL byte for byte. From integ/shared-writer
// (3cc117691179fb0dbffccecd91a327421315ea5c), manifest.rs and lib.rs.
const MAILBOX_BY_URL: &str = "SELECT url FROM main.mailboxes WHERE url = ?1 COLLATE BINARY";

pub(super) fn check_bound(reader: &SqliteReader, scope: &BoundScope) -> Result<()> {
    let sql = match scope.token() {
        Token::Mail => MAILBOX_BY_URL,
        _ => return Err(FAILED),
    };
    for id in scope.ids() {
        let mut count = 0;
        reader
            .query(sql, [id], |_| {
                count += 1;
                Ok(())
            })
            .map_err(sql_error)?;
        match count {
            0 => return Err(ErrorCode::AbilityScopeStale),
            1 => (),
            _ => return Err(FAILED),
        }
    }
    Ok(())
}
