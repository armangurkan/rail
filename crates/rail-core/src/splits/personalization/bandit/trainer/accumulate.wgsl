// One invocation per persisted arm, feature and positive/negative counter.
struct Observation {
    words: array<u32, 4>,
    category: u32,
    lane: u32,
}
struct Batch {
    count: u32,
    rows: array<Observation>,
}
@group(0) @binding(0) var<storage, read> batch: Batch;
@group(0) @binding(1) var<storage, read_write> counters: array<u32>;

@compute @workgroup_size(64)
fn accumulate(@builtin(global_invocation_id) id: vec3<u32>) {
    let index = id.x;
    let counter_count = arrayLength(&counters);
    if index >= counter_count { return; }
    let dimensions = counter_count / 4u;
    let arm = index / (dimensions * 2u);
    let feature = (index / 2u) % dimensions;
    let lane = arm * 2u + (index % 2u);
    var total = 0u;
    for (var row = 0u; row < batch.count; row += 1u) {
        let observation = batch.rows[row];
        if observation.lane == lane {
            var present = observation.category == feature;
            if feature < 128u {
                present = (observation.words[feature / 32u] & (1u << (feature % 32u))) != 0u;
            }
            if present { total += 1u; }
        }
    }
    counters[index] = total;
}
