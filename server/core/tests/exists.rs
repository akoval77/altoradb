#[path = "common/exists.rs"]
mod exists;

use exists::{
    positions, Calendar,
    Deadline::{self, Any, Through},
    Mode::{Exists, NotExists},
};

type Key = Option<i64>;
type Review = (Key, Option<Calendar>);

const EARLY: Calendar = (2028, 2, 29, 23, 59, 58);
const CUTOFF: Calendar = (2028, 2, 29, 23, 59, 59);
const LATE: Calendar = (2028, 3, 1, 0, 0, 0);
const REQUESTS: [Key; 4] = [Some(1), Some(2), Some(3), Some(4)];
const REVIEWS: [Review; 5] = [
    (Some(1), Some(EARLY)),
    (Some(1), Some(CUTOFF)),
    (Some(2), Some(LATE)),
    (Some(3), None),
    (None, Some(EARLY)),
];

#[track_caller]
fn check_ids(ids: &[Key], inner: &[Review], deadline: Deadline, present: &[i64], absent: &[i64]) {
    for (mode, expected) in [(Exists, present), (NotExists, absent)] {
        let actual: Vec<_> = positions(ids, inner, deadline, mode)
            .into_iter()
            .map(|i| ids[i].unwrap())
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn reviews_at_the_deadline_without_a_deadline_and_with_a_null_bound() {
    check_ids(&REQUESTS, &REVIEWS, Through(Some(CUTOFF)), &[1], &[2, 3, 4]);
    check_ids(&REQUESTS, &REVIEWS, Any, &[1, 2, 3], &[4]);
    check_ids(&REQUESTS, &REVIEWS, Through(None), &[], &[1, 2, 3, 4]);
}

#[test]
fn either_or_both_inputs_can_be_empty() {
    check_ids(&[], &REVIEWS, Any, &[], &[]);
    check_ids(&REQUESTS, &[], Any, &[], &[1, 2, 3, 4]);
    check_ids(&[], &[], Any, &[], &[]);
}

#[test]
fn a_late_review_does_not_hide_a_match_exactly_at_the_deadline() {
    let reviews = [
        (Some(1), Some(LATE)),
        (Some(1), None),
        (Some(1), Some(CUTOFF)),
    ];
    check_ids(&[Some(1)], &reviews, Through(Some(CUTOFF)), &[1], &[]);
    check_ids(&[Some(1)], &reviews, Through(Some(EARLY)), &[], &[1]);
}

#[test]
fn repeated_outer_keys_and_identical_projections_keep_their_multiplicity() {
    let keys = [Some(1), None, Some(1), Some(2), None, Some(2)];
    let projection = ["a", "b", "a", "c", "b", "c"];
    let deadline = Through(Some(CUTOFF));
    let present = positions(&keys, &REVIEWS, deadline, Exists);
    let absent = positions(&keys, &REVIEWS, deadline, NotExists);
    assert_eq!(present, [0, 2]);
    assert_eq!(absent, [1, 3, 4, 5]);
    let project = |rows: Vec<usize>| rows.into_iter().map(|i| projection[i]).collect::<Vec<_>>();
    assert_eq!(project(present), ["a", "a"]);
    assert_eq!(project(absent), ["b", "c", "b", "c"]);
    assert_eq!(positions(&keys, &REVIEWS, Any, NotExists), [1, 4]);
}

#[test]
fn each_manager_is_returned_once_regardless_of_the_number_of_reports() {
    // Те же сотрудники, что в join_alias.rs, с руководителем во внешней роли.
    let ids = [Some(1), Some(2), Some(3), Some(4)];
    let managers = [None, Some(1), Some(1), Some(9)];
    let employees = managers.map(|manager| (manager, None));
    check_ids(&ids, &employees, Any, &[1], &[2, 3, 4]);
}
