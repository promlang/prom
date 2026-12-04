//! bench/programs/records.prom

#[derive(Clone, Copy)]
struct Body {
    x: i64,
    y: i64,
    vx: i64,
    vy: i64,
    bounces: i64,
}

fn step(b: &Body) -> Body {
    let x = b.x + b.vx;
    let y = b.y + b.vy;
    if !(0..=10000).contains(&x) {
        return Body {
            vx: -b.vx,
            bounces: b.bounces + 1,
            ..*b
        };
    }
    if !(0..=10000).contains(&y) {
        return Body {
            vy: -b.vy,
            bounces: b.bounces + 1,
            ..*b
        };
    }
    Body { x, y, ..*b }
}

fn run(n: i64) -> i64 {
    let mut bodies: Vec<Body> = (1..=1000)
        .map(|i| Body {
            x: i * 37 % 10000,
            y: i * 91 % 10000,
            vx: i % 41 - 20,
            vy: i % 29 - 14,
            bounces: 0,
        })
        .collect();
    for _ in 0..n {
        bodies = bodies.iter().map(step).collect();
    }
    bodies.iter().fold(0, |total, b| {
        (total * 31 + b.x * 3 + b.y + b.bounces).rem_euclid(1000000007)
    })
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
