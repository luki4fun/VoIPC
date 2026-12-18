use super::*;

#[test]
fn the_figures_are_the_mean_the_nearest_rank_p95_and_the_max() {
    // 1..=20: the 19th of 20 is the p95 (nearest rank), whatever order they came in
    let mut v: Vec<f64> = (1..=20).map(f64::from).rev().collect();
    v.swap(3, 11);
    assert_eq!(
        Figures::of(&v),
        Figures {
            mean: 10.5,
            p95: 19.0,
            max: 20.0
        }
    );
    // One slow frame among fast ones shows in the max, not in the p95 of a long series
    let mut v = vec![2.0; 99];
    v.push(40.0);
    let f = Figures::of(&v);
    assert_eq!((f.p95, f.max), (2.0, 40.0));
    assert_eq!(Figures::of(&[]), Figures::default());
    assert_eq!(Figures::of(&[1.234_56]).mean, 1.23);
}
