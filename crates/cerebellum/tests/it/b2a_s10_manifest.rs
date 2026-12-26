//! What the published manifest says about the routes this module needs.

/// The module does not deny itself the vault it deposits captured logins into.
///
/// `browser.capture_login` stores the cookie it captures with one vault call,
/// `credential.deposit_cookie` on claustrum, which provides
/// `credentials-provider/v1`. The daemon refuses every route an opener's
/// `must_never_reach` names, whole capability at a time, so a deny edge on that
/// capability makes every deposit fail with `capability_forbidden` and the
/// person's sign-in is lost after they granted it.
///
/// The fence this module used to declare here moved to the vault: claustrum's
/// grant for `reserved:cerebellum` allows only `deposit` on the
/// `browser-session` category, so this module still cannot read a secret.
#[test]
fn the_manifest_does_not_deny_the_vault_the_capture_deposits_into() {
    let manifest = cerebellum::manifest::build("cerebellum");
    let capabilities = manifest
        .capabilities
        .as_ref()
        .expect("the manifest declares a capability grammar block");

    assert!(
        !capabilities
            .must_never_reach
            .iter()
            .any(|capability| capability == "credentials-provider/v1"),
        "the manifest denies credentials-provider/v1, so the daemon refuses the capture's \
         vault deposit route"
    );

    // The deny must not sit beside a requirement for the same capability --
    // claiming both is a self-contradiction, and the fleet lint reports it as
    // one. Asserted here so it is caught at our own gate rather than theirs.
    assert!(
        !capabilities.requires.iter().any(|requirement| capabilities
            .must_never_reach
            .contains(&requirement.capability)),
        "a capability is both required and forbidden, which is a manifest that contradicts \
         itself"
    );
}
