//! Decorates a square of real terrain on the CPU in vanilla's order, records what every item does,
//! makes the same again from the record and compares the two.
//!
//!     gpu_decorate_check <prepared game files> <cache folder> <seed> <first chunk x,z> <chunks a side> [--plant]
//!
//! `--plant` changes one block the record writes, which must be reported.
mod decorate;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (flags, args): (Vec<&String>, Vec<&String>) =
        args.iter().partition(|a| a.starts_with("--"));
    let [resources, _cache, seed, corner, side] = &args[..] else {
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
    if flags.iter().any(|f| *f == "--plant") {
        let write = items
            .iter_mut()
            .find_map(|item| item.writes.first_mut())
            .expect("a write to change");
        write.state = write.old;
        println!("planted: {:?} keeps its old block", write.pos);
    }
    let replayed = level.replay(&square, &items);
    let wrong = square.compare(&decorated, &replayed, &items);
    println!("replay: {wrong} chunks differ");
    std::process::exit(i32::from(wrong > 0));
}
