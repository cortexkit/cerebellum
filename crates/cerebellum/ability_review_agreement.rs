//! Reject a module built with different ability switches from its service.

#[path = "../cerebellum-ability-service/src/review_flags.rs"]
mod review_flags;

const _: () = {
    let service = cerebellum_ability_service::review_flags::ENABLED;
    let module = review_flags::ENABLED;
    let mut i = 0;
    while i < module.len() {
        assert!(module[i] == service[i], "ability review switches disagree");
        i += 1;
    }
};
