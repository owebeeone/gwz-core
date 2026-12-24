use super::*;

/// Operator ruling 2026-10-04: a member only the receiving workspace
/// records has nothing to import. Unselected, it takes no part: the import
/// succeeds for the paired selection and no transport call names it.
/// Selected, the selection cannot be served: it is unpaired, before any
/// transport call.
#[test]
fn a_member_only_the_receiver_records_takes_no_part_unless_selected() {
    let mut paired = request(vec![RepoKey::Root, member("mem_app"), member("mem_doc")]);
    paired
        .receivers
        .push(Participant::new(member("mem_new"), "new", "/D/new"));

    {
        let mut transport = transport();
        let imported = prepare_import(&paired, &mut transport, &NeverCancelled).unwrap();
        assert_eq!(
            imported
                .vector
                .iter()
                .map(|commit| commit.key.clone())
                .collect::<Vec<_>>(),
            vec![RepoKey::Root, member("mem_app"), member("mem_doc")]
        );
        assert!(!transport.calls().is_empty());
        assert!(
            transport
                .calls()
                .iter()
                .all(|call| !format!("{call:?}").contains("/D/new")),
            "{:?}",
            transport.calls()
        );
    }

    let mut transport = transport();
    let mut selected = paired.clone();
    selected.selected.push(member("mem_new"));
    assert_eq!(
        prepare_import(&selected, &mut transport, &NeverCancelled).unwrap_err(),
        ImportError::PairingIncomplete {
            missing: vec![member("mem_new")],
            moved: Vec::new(),
        }
    );
    assert!(transport.calls().is_empty());
}
