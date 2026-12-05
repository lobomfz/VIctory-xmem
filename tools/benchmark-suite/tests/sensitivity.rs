use victory_benchmark_suite::sensitivity::run_sensitivity_suite;

#[test]
fn benchmark_suite_detects_controlled_regression_improvement_and_null() {
    let cases = run_sensitivity_suite().expect("sensitivity suite runs cleanly");
    for c in &cases {
        assert!(
            c.passed,
            "sensitivity case {} failed: expected {}, got {:?} (change={:?}%, p={:?})",
            c.name, c.expected, c.observed, c.change_pct, c.p_value
        );
    }
}
