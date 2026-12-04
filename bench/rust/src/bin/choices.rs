//! bench/programs/choices.prom

enum Shape {
    Circle { r: i64 },
    Rect { w: i64, h: i64 },
    Tri { b: i64, h: i64 },
    Dot,
}

enum Size {
    Small,
    Medium,
    Large,
}

fn area(s: &Shape) -> i64 {
    match *s {
        Shape::Circle { r } => 3 * r * r,
        Shape::Rect { w, h } => w * h,
        Shape::Tri { b, h } => b * h / 2,
        Shape::Dot => 1,
    }
}

fn size_of(a: i64) -> Size {
    if a < 1000 {
        Size::Small
    } else if a < 5000 {
        Size::Medium
    } else {
        Size::Large
    }
}

fn run(n: i64) -> i64 {
    let shapes: Vec<Shape> = (1..=n)
        .map(|i| match i % 4 {
            0 => Shape::Circle { r: i % 100 },
            1 => Shape::Rect {
                w: i % 70,
                h: i % 90,
            },
            2 => Shape::Tri {
                b: i % 110,
                h: i % 60,
            },
            _ => Shape::Dot,
        })
        .collect();
    let (mut total, mut small, mut large) = (0i64, 0i64, 0i64);
    for s in &shapes {
        let a = area(s);
        total = (total + a) % 1000000007;
        match size_of(a) {
            Size::Small => small += 1,
            Size::Medium => total = (total + 1) % 1000000007,
            Size::Large => large += 1,
        }
    }
    (total * 1000 + small * 7 + large) % 1000000007
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
