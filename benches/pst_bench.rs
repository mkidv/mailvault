// SPDX-License-Identifier: MIT

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use mailvault::prelude::*;

fn bench_pst_write_read(c: &mut Criterion) {
    let mut group = c.benchmark_group("pst_messages");
    for &count in &[100usize, 500] {
        group.throughput(Throughput::Elements(count as u64));
        group.bench_with_input(BenchmarkId::new("write_batch", count), &count, |b, &n| {
            let msgs: Vec<MapiMessage> = (0..n)
                .map(|i| {
                    MapiMessage::new(format!("Bench Mail #{i}"))
                        .sender("Alice", "alice@mki.dev")
                        .body_plain("Benchmark payload body.")
                })
                .collect();
            b.iter(|| {
                let mut io = SparseRimIO::new(16 * 1024 * 1024);
                let mut store =
                    MapiStoreMut::create(&mut io, "Bench", CryptMethod::Permute).unwrap();
                let inbox = store.inbox_nid.unwrap();
                store.add_messages_batch(inbox, &msgs).unwrap();
                store.flush().unwrap();
            });
        });
    }
    group.finish();
}

criterion_group!(benches, bench_pst_write_read);
criterion_main!(benches);
