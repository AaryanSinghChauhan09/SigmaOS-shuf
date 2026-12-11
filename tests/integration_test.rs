use pretty_assertions::assert_eq;
use sigmaos_shuf::{head_shuffled, shuffle, shuffled_lines};

#[test]
fn shuffles_all_elements() {
    let input: Vec<String> = (0..10).map(|i| i.to_string()).collect();
    let out = shuffled_lines(&input, Some(42));
    assert_eq!(out.len(), 10);
    let mut sorted = out.clone();
    sorted.sort();
    assert_eq!(sorted, input);
}

#[test]
fn deterministic_with_seed() {
    let input: Vec<String> = (0..5).map(|i| i.to_string()).collect();
    assert_eq!(
        shuffled_lines(&input, Some(7)),
        shuffled_lines(&input, Some(7))
    );
}

#[test]
fn head_limits() {
    let input: Vec<String> = (0..10).map(|i| i.to_string()).collect();
    assert_eq!(head_shuffled(&input, 3, Some(1)).len(), 3);
}
