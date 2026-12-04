//! bench/programs/text.prom

fn run(n: i64) -> i64 {
    let mut rows = Vec::new();
    for i in 1..=n {
        let mut line = i.to_string();
        for j in 1..=9 {
            line += ",";
            line += &((i * 7919 + j * 104729) % 100003).to_string();
        }
        rows.push(line);
    }
    let doc = rows.join("\n");
    let mut total = 0;
    for line in doc.lines() {
        for piece in line.split(',') {
            if let Ok(v) = piece.parse::<i64>() {
                total = (total + v) % 1000000007;
            }
        }
    }
    let (mut sevens, mut commas, mut breaks, mut others) = (0i64, 0i64, 0i64, 0i64);
    for c in doc.chars() {
        match c {
            '7' => sevens += 1,
            ',' => commas += 1,
            '\n' => breaks += 1,
            _ => others += 1,
        }
    }
    (total * 7 + sevens * 1000003 + commas * 1009 + breaks * 13 + others) % 1000000007
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
