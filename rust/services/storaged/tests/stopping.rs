//! What was answered is kept, however the process ends. When the container stops, the host
//! waits a few seconds at most before it kills.

mod support;

use std::process::Command;
use std::time::Duration;

use serde_json::json;
use support::process::Process;
use support::{rows, seed, service, Scratch};

const ROUNDS: u64 = 12;
const MOVIES: i64 = 4;

/// Saves a growing position until the process is gone, and returns the last one answered.
fn save(socket: &std::path::Path, movie: i64, start: i64) -> i64 {
    let mut answered = 0;
    for position in start.. {
        let args = json!({ "movie_id": movie, "position": position, "duration": 1e9 });
        let command = "user_state.save_progress_with_watched";
        match Process::call(socket, "user-state", command, &json!({ "args": args })) {
            Some((200, _)) => answered = position,
            Some((status, reply)) => panic!("{status} {reply}"),
            None => break,
        }
    }
    answered
}

#[test]
fn an_answered_write_survives_the_end_of_the_process() {
    let scratch = Scratch::new("stopping");
    for id in 1..=MOVIES {
        let sql = format!(
            "INSERT INTO movies (id, path, code, folder_levels, media_root, content_role) \
             VALUES ({id}, '/m/a/{id}.mkv', 'c', 'a', '/m', 'main')"
        );
        seed(&service(&scratch), &sql);
    }
    for round in 0..ROUNDS {
        let mut process = Process::start(scratch.path());
        let socket = process.socket.clone();
        let start = 1 + 100_000 * round as i64;
        let answered: Vec<i64> = std::thread::scope(|scope| {
            let save = |movie| {
                let socket = &socket;
                scope.spawn(move || save(socket, movie, start))
            };
            let writers: Vec<_> = (1..=MOVIES).map(save).collect();
            std::thread::sleep(Duration::from_millis(100 + 7 * round));
            if round % 2 == 1 {
                let id = process.child.id().to_string();
                let sent = Command::new("kill").args(["-TERM", &id]).status();
                assert!(sent.unwrap().success());
                std::thread::sleep(Duration::from_millis(round / 2));
            }
            process.child.kill().unwrap();
            process.child.wait().unwrap();
            writers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        let sql = "SELECT playback_position_ticks / 10000000 FROM user_data ORDER BY item_id";
        let stored = rows(&service(&scratch), sql);
        for (stored, answered) in stored.iter().zip(&answered) {
            let stored = stored[0].as_i64().unwrap();
            assert!(*answered >= start, "nothing was answered in round {round}");
            // The next one may have been saved without an answer.
            assert!(
                (*answered..=answered + 1).contains(&stored),
                "round {round}: answered {answered}, stored {stored}"
            );
        }
        assert_eq!(stored.len(), answered.len());
    }
}
