//! The health export's advice follows its numbers.

use turbovault_export::create_health_report;

/// Ten links in every note, nothing broken, nothing orphaned: no advice.
/// Measured against every possible pair of notes, the old bar asked a
/// 1,000-note vault for 49,950 links.
#[test]
fn a_well_linked_vault_gets_no_link_density_advice() {
    let report = create_health_report("vault", 100, 1000, 10_000, 0, 0);
    assert_eq!(report.status, "Healthy");
    assert!(
        report.recommendations.is_empty(),
        "{:?}",
        report.recommendations
    );
}

#[test]
fn a_sparsely_linked_vault_is_told_how_sparse() {
    let report = create_health_report("vault", 90, 200, 50, 0, 0);
    assert_eq!(
        report.recommendations,
        [
            "Low link density: 0.2 links per note. Consider adding more cross-references between notes."
        ]
    );
}
