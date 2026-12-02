//! Run the quality contracts over one JSON file of questions and print the failures.
//!
//! Usage: check_question_file <file.json>
//!
//! The file holds an array of questions in the generated-row shape. The output is a JSON
//! array of `{ "index": n, "reasons": [...] }`, one entry per failing row, so a generation
//! step can drop failing rows before they are appended to output/new_level/questions.

use serde::Serialize;
use std::{env, fs, process};

mod quality_contracts;
mod utils;

#[derive(Serialize)]
struct Failure {
    index: usize,
    reasons: Vec<String>,
}

fn main() {
    let Some(path) = env::args().nth(1) else {
        eprintln!("usage: check_question_file <file.json>");
        process::exit(2);
    };
    let questions: Vec<utils::Question> = match fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|e| e.to_string()))
    {
        Ok(questions) => questions,
        Err(e) => {
            eprintln!("read {} failed: {}", path, e);
            process::exit(1);
        }
    };

    let failures: Vec<Failure> = questions
        .iter()
        .enumerate()
        .filter_map(|(index, question)| {
            let reasons = quality_contracts::validate_quality_contracts(question);
            (!reasons.is_empty()).then_some(Failure { index, reasons })
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string_pretty(&failures).expect("serialize failures")
    );
    eprintln!("{} rows, {} failing", questions.len(), failures.len());
}
