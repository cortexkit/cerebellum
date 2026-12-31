use super::*;

#[test]
fn strict_inbox_reads_do_not_confuse_a_missing_object_with_an_empty_list() {
    fn check<T: std::fmt::Debug + PartialEq>(decode: impl Fn(&Desc) -> Option<T> + Copy) {
        let strict = inbox_items(Err(MailError::ObjectGone), decode);
        assert_eq!(strict, Err(MailError::ObjectGone));
        assert!(gone_is_empty(strict).unwrap().is_empty());

        let strict = inbox_items(Ok(Desc::list(&[]).unwrap()), decode);
        assert!(strict.as_ref().unwrap().is_empty());
        assert!(gone_is_empty(strict).unwrap().is_empty());

        let deadline = inbox_items(Err(MailError::Expired), decode);
        assert_eq!(gone_is_empty(deadline), Err(MailError::Expired));
    }

    check(Desc::as_i32);
    check(|date| {
        let second = date.as_unix_second();
        (second.is_some() || date.is_missing()).then_some(second)
    });
}
