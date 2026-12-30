//! What the scripted agents say about each task.

/// The texts of one task, as the user reads them on the page.
#[derive(Debug)]
pub struct Story {
    pub interpretation: String,
    pub features: Vec<String>,
    pub screens: Vec<String>,
    /// Kind ("new" or "changed") and what.
    pub changes: Vec<(&'static str, String)>,
    pub findings: Vec<String>,
    pub decisions: Vec<String>,
}

/// A story written for one task.
struct Written {
    id: &'static str,
    interpretation: &'static str,
    features: &'static [&'static str],
    screens: &'static [&'static str],
    changes: &'static [(&'static str, &'static str)],
    findings: &'static [&'static str],
    decisions: &'static [&'static str],
}

const WRITTEN: &[Written] = &[
    Written {
        id: "LRN-003",
        interpretation: "Learners get one search box that finds courses, lessons and their own notes.",
        features: &[
            "Type a few letters and see matches at once",
            "Tell courses, lessons and notes apart",
            "Find only your own notes, never another person's",
        ],
        screens: &[
            "Home: a search box at the top",
            "New page with the matches, grouped by kind",
        ],
        changes: &[
            ("new", "Search endpoint over courses, lessons and notes"),
            ("new", "Page with the matches"),
            ("changed", "Home page gets a search box"),
        ],
        findings: &["The course list already loads in pages, so search reuses that."],
        decisions: &[
            "Plain text search of the database, no search server",
            "Notes are searched only for their owner",
        ],
    },
    Written {
        id: "LRN-004",
        interpretation: "A finished course gives a certificate as a PDF, which others can check.",
        features: &[
            "Download a certificate after finishing a course",
            "Check a certificate by its number",
            "See all your certificates in one list",
        ],
        screens: &[
            "Course: a download button once it is finished",
            "New page to check a certificate",
        ],
        changes: &[
            ("new", "Certificate with a number that cannot be guessed"),
            ("new", "Page that checks a certificate"),
            ("new", "Package that writes PDF files"),
        ],
        findings: &["A checking page shows a person's name, so who may see it matters."],
        decisions: &[
            "The PDF is made when it is asked for, not stored",
            "A certificate stays valid when the course changes",
        ],
    },
    Written {
        id: "LRN-011",
        interpretation: "Managers download the numbers on the dashboard as an Excel file.",
        features: &[
            "Download the report that is on the screen",
            "Open it in Excel with proper dates and numbers",
        ],
        screens: &["Reports: an Export button"],
        changes: &[
            ("new", "Endpoint that returns the report as a file"),
            ("new", "Package that writes Excel files"),
            ("changed", "Reports get an Export button"),
        ],
        findings: &["The weekly email counts the same numbers, so both use one query."],
        decisions: &[
            "One sheet, with the columns of the screen",
            "At most 10,000 rows in one file",
        ],
    },
    Written {
        id: "LRN-012",
        interpretation: "Learners ask questions under a lesson, and authors answer there.",
        features: &[
            "Write a comment under a lesson",
            "Answer a comment as the author",
            "Delete your own comment",
        ],
        screens: &["Lesson: comments under the text"],
        changes: &[
            ("new", "Table for comments"),
            ("new", "Comments under each lesson"),
        ],
        findings: &["Lessons have no comments yet, and nothing has to move."],
        decisions: &[
            "One level of answers, no deeper threads",
            "No emails about new comments yet",
        ],
    },
    Written {
        id: "LRN-013",
        interpretation: "Authors copy a course that works and change the copy.",
        features: &[
            "Duplicate a course with all its lessons",
            "Edit the copy without touching the original",
        ],
        screens: &["Courses: Duplicate in the menu of a course"],
        changes: &[
            ("new", "Endpoint that copies a course"),
            ("changed", "Course menu gets Duplicate"),
        ],
        findings: &["Learners and their progress belong to the original, so they are not copied."],
        decisions: &["The copy is a draft until it is published"],
    },
    Written {
        id: "LRN-014",
        interpretation: "A lesson that was opened once can be read without a connection.",
        features: &[
            "Read an opened lesson on the train",
            "See clearly that there is no connection",
        ],
        screens: &["Lesson: a line that says it is a saved copy"],
        changes: &[
            ("new", "The browser keeps opened lessons"),
            ("changed", "Lesson page works without a connection"),
        ],
        findings: &["Videos are large, so only text and pictures are kept."],
        decisions: &["Keep the last twenty lessons"],
    },
];

fn owned(all: &[&str]) -> Vec<String> {
    all.iter().map(ToString::to_string).collect()
}

/// The texts for this task. A task without its own, such as one the user added, gets general ones from its title.
pub fn story(id: &str, title: &str) -> Story {
    if let Some(x) = WRITTEN.iter().find(|x| x.id == id) {
        return Story {
            interpretation: x.interpretation.into(),
            features: owned(x.features),
            screens: owned(x.screens),
            changes: x.changes.iter().map(|&(k, w)| (k, w.into())).collect(),
            findings: owned(x.findings),
            decisions: owned(x.decisions),
        };
    }
    Story {
        interpretation: format!(
            "People get one page for \"{title}\". It loads fast, says what went wrong and works on a phone."
        ),
        features: owned(&[
            "See everything in one list, newest first",
            "Open a row for the details",
            "Know at once when something could not be done",
        ]),
        screens: owned(&["A new page", "Home: a link to it"]),
        changes: vec![
            ("new", "Table for what the page shows".into()),
            ("new", "Page with that list".into()),
            ("changed", "Home page gets a link".into()),
        ],
        findings: owned(&["The course list already loads in pages of fifty, so this reuses it."]),
        decisions: owned(&["One list without tabs", "Administrators only for now"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::project::TASKS;

    fn words(text: &str) -> usize {
        text.split_whitespace().count()
    }

    #[test]
    fn every_written_story_belongs_to_a_task() {
        for x in WRITTEN {
            assert!(TASKS.iter().any(|t| t.id == x.id), "{}", x.id);
        }
    }

    #[test]
    fn the_texts_are_short_enough_to_read() {
        let added = story("ADD-001", "Something the user typed");
        for s in TASKS.iter().map(|t| story(t.id, t.title)).chain([added]) {
            assert!(s.features.len() <= 5 && s.findings.len() <= 3, "{s:?}");
            assert!(s.features.iter().all(|x| words(x) < 15), "{s:?}");
            assert!(s.changes.iter().all(|(_, x)| words(x) < 12), "{s:?}");
        }
    }
}
