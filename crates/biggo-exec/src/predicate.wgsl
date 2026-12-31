// An i64 is represented by its low and high u32 words, even on devices without shader-i64.
@group(0) @binding(0) var<storage, read> input_data: array<vec2<u32>>;
@group(0) @binding(1) var<storage, read_write> flags: array<u32>;

fn less(a: vec2<u32>, b: vec2<u32>) -> bool {
    return bitcast<i32>(a.y) < bitcast<i32>(b.y) || (a.y == b.y && a.x < b.x);
}

fn contains_key(key: vec2<u32>, begin: u32, end: u32) -> bool {
    var low = begin;
    var high = end;
    while low < high {
        let middle = low + (high - low) / 2u;
        let value = input_data[middle];
        if all(value == key) { return true; }
        if less(value, key) { low = middle + 1u; }
        else { high = middle; }
    }
    return false;
}

@compute @workgroup_size(128)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let row = id.x;
    let rows = arrayLength(&flags);
    if row >= rows { return; }
    flags[row] = select(0u, 1u, PREDICATE);
}
