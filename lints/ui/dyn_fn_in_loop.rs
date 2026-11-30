fn total(prices: &[u32], price: &dyn Fn(u32) -> u32) -> u32 {
    let mut sum = 0;
    for p in prices {
        sum += price(*p); // lint
    }
    sum
}

fn boxed(n: u32, mut f: Box<dyn FnMut(u32)>) {
    for i in 0..n {
        f(i); // lint
    }
}

fn once(f: &dyn Fn() -> u32) -> u32 {
    f()
}

fn generic(prices: &[u32], price: impl Fn(u32) -> u32) -> u32 {
    let mut sum = 0;
    for p in prices {
        sum += price(*p);
    }
    sum
}

trait Visit {
    fn each(&self, items: &[u32], f: &dyn Fn(u32));
}

struct S;

impl Visit for S {
    fn each(&self, items: &[u32], f: &dyn Fn(u32)) {
        for i in items {
            f(*i);
        }
    }
}

impl S {
    fn inherent(&self, items: &[u32], f: &dyn Fn(u32)) {
        for i in items {
            f(*i); // lint
        }
    }
}

fn retry(notify: &dyn Fn(u32)) {
    let mut tries = 0;
    loop {
        notify(tries);
        tries += 1;
        if tries > 3 {
            break;
        }
    }
}

fn main() {
    retry(&|_| {});
    total(&[1], &|p| p);
    boxed(1, Box::new(|_| {}));
    once(&|| 1);
    generic(&[1], |p| p);
    S.each(&[1], &|_| {});
    S.inherent(&[1], &|_| {});
}
