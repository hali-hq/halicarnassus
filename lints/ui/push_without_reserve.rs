fn known_length(items: &[u32]) -> Vec<u32> {
    let mut out = Vec::new(); // lint
    for x in items {
        out.push(x * 2);
    }
    out
}

fn range(n: usize) -> Vec<usize> {
    let mut out = vec![]; // lint
    for i in 0..n {
        out.push(i);
    }
    out
}

fn filtered(items: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for x in items.iter().filter(|x| **x > 1) {
        out.push(*x);
    }
    out
}

fn conditional(items: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for x in items {
        if *x > 1 {
            out.push(*x);
        }
    }
    out
}

fn early_exit(items: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for x in items {
        if *x == 0 {
            continue;
        }
        out.push(*x);
    }
    out
}

fn with_capacity(items: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(items.len());
    for x in items {
        out.push(*x);
    }
    out
}

fn main() {
    known_length(&[1]);
    range(3);
    filtered(&[1]);
    conditional(&[1]);
    early_exit(&[1]);
    with_capacity(&[1]);
}
