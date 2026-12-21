#![allow(dead_code, unused_imports)]

#[path = "../bin/utils.rs"]
mod utils;

use utils::{Question, read_questions_from_stage, remove_ai_json_syntax, write_questions_to_stage};

const ROW: &str = r#"{
    "level_name": "n3",
    "category_id": CATEGORY,
    "category_name": "文脈規定",
    "sentence": "次の文の（　　）に入るものを選びなさい。",
    "prerequisites": null,
    "sub_questions": [{
        "id": 0,
        "sentence": "会議の（　　）を決める。",
        "select_answer": [
            {"key": "1", "value": "日程"}, {"key": "2", "value": "日向"},
            {"key": "3", "value": "日課"}, {"key": "4", "value": "日没"}
        ],
        "answer": "1"
    }]
}"#;

fn row_with_category(category: &str) -> Question {
    serde_json::from_str(&ROW.replace("CATEGORY", category)).expect("row parses")
}

#[test]
fn category_id_is_a_string_whether_the_source_wrote_a_number_or_a_string() {
    assert_eq!(row_with_category("9").category_id.as_deref(), Some("9"));
    assert_eq!(row_with_category("\"9\"").category_id.as_deref(), Some("9"));
    assert_eq!(row_with_category("\"09\"").category_id.as_deref(), Some("09"));
}

#[test]
fn a_missing_category_id_stays_none_and_level_id_defaults_to_zero() {
    let json = ROW.replace("\"category_id\": CATEGORY,", "");
    let question: Question = serde_json::from_str(&json).unwrap();
    assert_eq!(question.category_id, None);
    assert_eq!(question.level_id, 0);
}

#[test]
fn a_row_without_sub_questions_field_is_rejected() {
    let json = r#"{"level_name":"n3","category_name":"x","sentence":"y","prerequisites":null}"#;
    assert!(serde_json::from_str::<Question>(json).is_err());
}

#[test]
fn remove_ai_json_syntax_strips_fences_and_leaves_plain_json() {
    assert_eq!(remove_ai_json_syntax("```json\n[{\"a\": 1}]\n```"), "[{\"a\": 1}]");
    assert_eq!(remove_ai_json_syntax("```\n[1]\n```"), "[1]");
    assert_eq!(remove_ai_json_syntax("  [1, 2]  "), "[1, 2]");
    assert_eq!(remove_ai_json_syntax("[\"```\"]"), "[\"```\"]");
}

#[test]
fn stage_files_round_trip() {
    let level = format!("unit_test_level_{}", std::process::id());
    let questions = vec![row_with_category("9"), row_with_category("\"4\"")];

    write_questions_to_stage(&level, "stage.json", &questions).unwrap();
    let read = read_questions_from_stage(&level, "stage.json");
    std::fs::remove_dir_all(utils::level_dir(&level)).unwrap();

    let read = read.unwrap();
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].category_id.as_deref(), Some("9"));
    assert_eq!(read[1].category_id.as_deref(), Some("4"));
    assert_eq!(read[0].sub_questions[0].select_answer[2].value, "日課");
    assert_eq!(
        serde_json::to_string(&read).unwrap(),
        serde_json::to_string(&questions).unwrap()
    );
}

#[test]
fn reading_a_missing_stage_file_is_an_error_not_a_panic() {
    assert!(read_questions_from_stage("no_such_level_for_tests", "none.json").is_err());
}
