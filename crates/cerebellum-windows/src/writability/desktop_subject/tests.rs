use super::*;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, WinWorldSid, DISABLE_MAX_PRIVILEGE, WELL_KNOWN_SID_TYPE,
};

fn sid(kind: WELL_KNOWN_SID_TYPE) -> [u32; (SECURITY_MAX_SID_SIZE as usize).div_ceil(4)] {
    let mut storage = [0; (SECURITY_MAX_SID_SIZE as usize).div_ceil(4)];
    let mut size = size_of_val(&storage) as u32;
    // The output is an aligned allocation sized for the largest supported SID.
    assert_ne!(
        unsafe { CreateWellKnownSid(kind, null_mut(), storage.as_mut_ptr().cast(), &mut size) },
        0
    );
    storage
}

pub(in crate::writability) fn filter(extra_deny_only: bool, restricting_sid: bool) -> OwnedHandle {
    let primary = primary_token().unwrap();
    let mut administrators = sid(WinBuiltinAdministratorsSid);
    let mut everyone = sid(WinWorldSid);
    let disabled = [
        SID_AND_ATTRIBUTES {
            Sid: administrators.as_mut_ptr().cast(),
            Attributes: 0,
        },
        SID_AND_ATTRIBUTES {
            Sid: everyone.as_mut_ptr().cast(),
            Attributes: 0,
        },
    ];
    let mut output = null_mut();
    let restrict = if restricting_sid {
        &disabled[1] as *const _
    } else {
        null()
    };
    // The source token and all SID storage remain live for CreateRestrictedToken.
    let ok = unsafe {
        CreateRestrictedToken(
            primary.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            if extra_deny_only { 2 } else { 1 },
            disabled.as_ptr(),
            0,
            null(),
            u32::from(restricting_sid),
            restrict,
            &mut output,
        )
    };
    assert_ne!(ok, 0, "{}", io::Error::last_os_error());
    // CreateRestrictedToken transferred ownership of the new token.
    duplicate_impersonation_token(&unsafe { OwnedHandle::from_raw_handle(output) }).unwrap()
}

#[test]
fn windows_desktop_acl_subject_accepts_runner_and_admin_filtered_tokens() {
    check_account(&impersonation_token().unwrap())
        .expect("runner token must match the console account");
    let filtered = namespace_diagnostics::browser_impersonation_token().unwrap();
    check_account(&filtered).expect("the Administrators deny-only group is permitted");
    assert!(!has_ownership_privilege(&filtered).unwrap());
}

#[test]
fn windows_desktop_acl_subject_refuses_restricting_sids() {
    let token = filter(false, true);
    assert_ne!(unsafe { IsTokenRestricted(token.as_raw_handle()) }, 0);
    assert!(
        check_account(&token).is_err(),
        "restricting SID was admitted"
    );
}

#[test]
fn windows_desktop_acl_subject_refuses_a_different_sid() {
    let token = impersonation_token().unwrap();
    assert!(
        check_user(token.as_raw_handle(), &sid(WinWorldSid)).is_err(),
        "different SID was admitted"
    );
}

#[test]
fn windows_desktop_acl_subject_refuses_additional_deny_only_groups() {
    let token = filter(true, false);
    assert_eq!(unsafe { IsTokenRestricted(token.as_raw_handle()) }, 0);
    assert!(
        check_account(&token).is_err(),
        "extra deny-only group was admitted"
    );
}

#[test]
fn windows_namespace_dacl_denial_withholds_for_either_ownership_privilege() {
    use InstallWritability::*;
    for name in ["SeRestorePrivilege", "SeTakeOwnershipPrivilege"] {
        for attributes in [0, 2] {
            let entry = LUID_AND_ATTRIBUTES {
                Luid: privilege_id(name).unwrap(),
                Attributes: attributes,
            };
            assert_eq!(
                namespace_privilege_floor(NotWritable, || ownership_privilege_in(&[entry])),
                Unknown,
                "DACL denial trusted with {name} present"
            );
        }
    }
    assert_eq!(
        namespace_privilege_floor(NotWritable, || ownership_privilege_in(&[])),
        NotWritable
    );
    assert_eq!(
        namespace_privilege_floor(Writable, || panic!("not needed for a positive grant")),
        Writable
    );
}

#[test]
fn windows_desktop_token_reads_sized_session_logon_and_groups() {
    let evaluated = DesktopAclToken::current().unwrap();
    for (name, class) in [
        ("TokenStatistics", TokenStatistics),
        ("TokenUser", TokenUser),
        ("TokenGroups", TokenGroups),
        ("TokenSessionId", TokenSessionId),
        ("TokenElevation", TokenElevation),
        ("TokenPrivileges", TokenPrivileges),
    ] {
        // The old path probed every class with a null buffer. Record which
        // class returns a length error on this host, without logging any data.
        let mut bytes = 0;
        let ok = unsafe {
            GetTokenInformation(
                evaluated.0.as_raw_handle(),
                class,
                null_mut(),
                0,
                &mut bytes,
            )
        };
        let sizing_status = (ok == 0)
            .then(io::Error::last_os_error)
            .and_then(|error| error.raw_os_error());
        println!(
            "desktop ACL duplicate {name}: null/zero sizing status={:?}, bytes={bytes}",
            sizing_status
        );
        if sizing_status == Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            println!(
                "desktop ACL duplicate {name}: sized data query={:?}",
                token_data(evaluated.0.as_raw_handle(), class).map(drop)
            );
        }
    }
    let facts = evaluated.facts().expect("read the desktop ACL duplicate");
    assert!(!facts.user_sid.is_empty());
    assert!(!facts.groups.is_empty());
}

#[test]
fn windows_desktop_token_does_not_use_a_failed_length_query_as_evidence() {
    let bad_length = || io::Error::from_raw_os_error(ERROR_BAD_LENGTH as i32);
    let read = sized_token_data(|buffer, capacity, written| {
        *written = 4;
        if buffer.is_null() {
            assert_eq!(capacity, 0);
            return Err(bad_length());
        }
        assert_eq!(capacity, 4, "allocate exactly the reported byte count");
        // The test writer supplies one properly aligned u32.
        unsafe { *buffer.cast::<u32>() = 42 };
        Ok(())
    })
    .unwrap();
    assert_eq!(read.value::<u32>().unwrap(), 42);

    let failed_read = sized_token_data(|_, _, written| {
        *written = 4;
        Err(bad_length())
    });
    assert_eq!(
        failed_read.err().and_then(|error| error.raw_os_error()),
        Some(ERROR_BAD_LENGTH as i32),
        "a failed data read must not become token evidence"
    );

    let no_size = sized_token_data(|buffer, _, _| {
        assert!(
            buffer.is_null(),
            "a length error without a usable size cannot proceed to the data read"
        );
        Err(bad_length())
    });
    assert_eq!(
        no_size.err().and_then(|error| error.raw_os_error()),
        Some(ERROR_BAD_LENGTH as i32)
    );
}
