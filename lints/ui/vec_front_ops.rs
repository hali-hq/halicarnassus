fn drain_front(mut queue: Vec<u32>) {
    while !queue.is_empty() {
        let _ = queue.remove(0); // lint
    }
}

fn push_front(items: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for x in items {
        out.insert(0, *x); // lint
    }
    out
}

fn once(mut v: Vec<u32>) -> u32 {
    v.remove(0)
}

fn not_front(mut v: Vec<u32>) {
    for _ in 0..2 {
        v.remove(1);
    }
}

fn fresh_each_time(chunks: &[Vec<u32>]) {
    for c in chunks {
        let mut found = c.clone();
        found.remove(0);
    }
}

fn main() {
    fresh_each_time(&[vec![1]]);
    drain_front(vec![1]);
    push_front(&[1]);
    once(vec![1]);
    not_front(vec![1, 2, 3]);
}
