use super::super::{gpu::Geometry, parse::parse_on, Index};
use super::*;

#[test]
fn order_errors_and_panics() {
    let go = AtomicBool::new(false);
    let square = |i: usize| Ok(i * i);
    for threads in [1, 7] {
        let squares = map(threads, 0..1000, |i| i % 13, &go, square).unwrap();
        assert!(squares.iter().enumerate().all(|(i, v)| i * i == *v));
        let error = map(
            threads,
            0..1000,
            |i| *i,
            &go,
            |i| {
                if i % 300 == 299 {
                    Err(format!("task {i}"))
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(error.unwrap_err(), "task 299");
        let panicked = map(
            threads,
            0..100,
            |_| 0,
            &go,
            |i| {
                assert_ne!(i, 50, "expected by this test");
                Ok(())
            },
        );
        assert_eq!(panicked.unwrap_err(), "PCB worker failed");
        let stop = AtomicBool::new(true);
        assert_eq!(
            map(threads, 0..9, |_| 0, &stop, square).unwrap_err(),
            "Cancelled"
        );
        assert!(map(threads, 0..0, |_| 0, &go, square).unwrap().is_empty());

        let parts = (0..50).map(|n| (n, vec![n.to_string(); n])).collect();
        let all: Vec<String> = concat(threads, parts, &go, Vec::into_iter).unwrap();
        assert_eq!(all.len(), 49 * 50 / 2);
        assert!(all[all.len() - 49..].iter().all(|s| s == "49"));
        let short = vec![(2, vec![1, 2]), (3, vec![1, 2])];
        assert!(concat(threads, short, &go, Vec::into_iter).is_err());
    }
}

#[test]
fn jobs_split_until_all_is_done() {
    fn count<'a>(work: &'a mut [u32], jobs: &Jobs<'a>) -> Result<(), String> {
        if work.len() > 10 {
            let (a, b) = work.split_at_mut(work.len() / 2);
            jobs.push(a.len(), move |jobs| count(a, jobs));
            return count(b, jobs);
        }
        work.iter_mut().for_each(|w| *w += 1);
        Ok(())
    }
    for threads in [1, 7] {
        let mut work = vec![0; 100_000];
        let jobs = Jobs::new();
        let all = &mut work[..];
        jobs.push(1, move |jobs| count(all, jobs));
        jobs.run(threads, &AtomicBool::new(false)).unwrap();
        assert!(work.iter().all(|w| *w == 1));

        let jobs = Jobs::new();
        jobs.push(1, |jobs| {
            jobs.push(1, |_| panic!("expected by this test"));
            Ok(())
        });
        assert!(jobs.run(threads, &AtomicBool::new(false)).is_err());
        let jobs = Jobs::new();
        jobs.push(1, |_| Err("no".into()));
        assert!(jobs.run(threads, &AtomicBool::new(false)).is_err());
    }
}

// VTX_PCB_BOARDS=/path cargo test ... -- --ignored real_boards
#[test]
#[ignore = "reads every .kicad_pcb below the folder VTX_PCB_BOARDS"]
fn real_boards_do_not_depend_on_threads() {
    let mut folders = vec![std::path::PathBuf::from(
        std::env::var_os("VTX_PCB_BOARDS").expect("VTX_PCB_BOARDS"),
    )];
    let go = AtomicBool::new(false);
    let mut boards = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            if !super::super::matches(&path) {
                continue;
            }
            println!("{}", path.display());
            let bytes = std::fs::read(&path).unwrap();
            let [a, b] = [1, 16].map(|n| parse_on(n, &bytes, &go).unwrap());
            assert!(format!("{a:?}") == format!("{b:?}"), "board");
            let [x, y] = [1, 16].map(|n| Geometry::build_on(n, &a, &go).unwrap());
            assert!(x.same(&y), "geometry");
            let [x, y] = [1, 16].map(|n| Index::build_on(n, &a, &go).unwrap());
            assert!(x.same(&y, &a), "index");
            boards += 1;
        }
    }
    assert!(boards > 0);
}
