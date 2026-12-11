use super::*;

#[test]
fn release_lower_report_requires_a_readable_report_and_adjacent_commit() {
    let dir = fakes::TempDir::new("xtask-release-lower-report-evidence");
    let report = dir.path().join("head.json");
    let report_path = report.to_str().expect("temporary path is UTF-8");

    assert_eq!(
        read_release_lower_report(report_path).unwrap(),
        None,
        "a missing report is no evidence"
    );

    fs::create_dir(&report).unwrap();
    assert!(
        read_release_lower_report(report_path).is_err(),
        "a directory is not a readable report"
    );
    fs::remove_dir(&report).unwrap();
    fs::write(&report, "{}\n").unwrap();
    assert_eq!(
        read_release_lower_report(report_path).unwrap(),
        None,
        "a report without its commit sidecar is no evidence"
    );

    let sidecar = dir.path().join("commit");
    fs::create_dir(&sidecar).unwrap();
    assert!(
        read_release_lower_report(report_path).is_err(),
        "a directory is not a readable commit sidecar"
    );
    fs::remove_dir(&sidecar).unwrap();
    fs::write(&sidecar, "release-sha\n").unwrap();
    assert_eq!(
        read_release_lower_report(report_path).unwrap(),
        Some(("release-sha".to_owned(), "{}\n".to_owned()))
    );
}
