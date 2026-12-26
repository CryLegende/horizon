//! Decorates a square of real terrain on the CPU in vanilla's order, records what every item does,
//! decorates it again on the GPU and compares each item's changes and events, and the blocks and
//! heightmaps at the end. Items of kinds without a shader are replayed from the record, so any kind
//! can be tried in its full context.
//!
//!     gpu_decorate_check <prepared game files> <cache folder> <seed> <first chunk x,z> <chunks a side>
//!         [--kind spring] [--backend serial|rounds|replay] [--plant] [--only] [--synthetic 18] [--runs 9]
//!
//! `--kind` takes a shader's name or part of a feature's. It first asks the survival table and the
//! CPU's registry the same questions.
//! `--backend replay` needs no GPU: it rebuilds the chunks from the record alone. `--plant` changes
//! one block the record writes, which must be reported.
//!
//! For measuring: `--runs` repeats the batch for a median time, `--only` leaves out the items of other
//! kinds, and `--synthetic` gives that share of chunks an item with a tree's cost (checked between
//! the two GPU backends).
mod check;
mod decorate;
mod survival;

use horizon_gpu_terrain::decor::{Backend, Tables};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut take = |flag: &str| {
        let at = args.iter().position(|a| a == flag)?;
        args.remove(at);
        Some(if at < args.len() {
            args.remove(at)
        } else {
            panic!("{flag} takes a value")
        })
    };
    let kind = take("--kind").unwrap_or_else(|| "spring".into());
    let backend = take("--backend").unwrap_or_else(|| "serial".into());
    let [synthetic, runs] = [("--synthetic", 0), ("--runs", 1)]
        .map(|(flag, or)| take(flag).map_or(or, |v| v.parse().expect("a number")));
    let name = backend.clone();
    let plant = args.iter().any(|a| a == "--plant");
    let only = args.iter().any(|a| a == "--only");
    args.retain(|a| a != "--plant" && a != "--only");
    let [resources, cache, seed, corner, side] = &args[..] else {
        panic!("see the first lines of this example");
    };
    let level = decorate::Level::open(resources, seed.parse().expect("a seed"));
    let (x, z) = corner.split_once(',').expect("x,z");
    let [x, z]: [i32; 2] = [x, z].map(|v| v.parse().expect("a chunk"));
    let square = decorate::Square::new([x, z], side.parse().expect("chunks a side"));
    let start = std::time::Instant::now();
    let (decorated, mut items) = level.decorate(&square);
    println!(
        "CPU: {} centres, {} items, {} writes in {:?}",
        square.centres().len(),
        items.len(),
        items.iter().map(|i| i.writes.len()).sum::<usize>(),
        start.elapsed()
    );
    let parts = level.generator.decor_parts().expect("a level for the GPU");
    let survival = parts.survival.expect("block survival");
    let mismatched = survival::check(survival, level.registry);
    if plant {
        let tables = Tables::new(&parts).expect("tables");
        let write = items
            .iter_mut()
            .filter(|item| check::chosen(&tables, item, &kind))
            .find_map(|item| item.writes.first_mut())
            .expect("a write to change");
        write.state = write.old;
        println!("planted: {:?} keeps its old block", write.pos);
    }
    let wrong = if backend == "replay" {
        let replayed = level.replay(&square, &items);
        square.compare(&decorated, &replayed, &items)
    } else {
        let backend = match backend.as_str() {
            "serial" => Backend::Serial,
            "rounds" => Backend::Rounds,
            other => panic!("no backend {other}"),
        };
        let options = check::Options {
            kind,
            backend,
            only,
            synthetic: synthetic as u32,
            runs,
        };
        check::gpu(
            &level,
            &square,
            &decorated,
            &items,
            &options,
            cache.as_ref(),
        )
    };
    println!("{}: {wrong} differences", name);
    let wrong = wrong + mismatched;
    std::process::exit(i32::from(wrong > 0));
}
