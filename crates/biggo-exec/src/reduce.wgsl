// One partial per workgroup. A signed 96-bit lane holds all 128 i64 inputs
// without wraparound. The host merges these partials into its i128 accumulator.
const operation: u32 = OPERATION;
@group(0) @binding(0) var<storage, read> input_data: array<vec2<u32>>;
@group(0) @binding(1) var<storage, read_write> output_data: array<vec4<u32>>;
var<workgroup> shared_values: array<vec4<u32>, 128>;

fn merge(a: vec4<u32>, b: vec4<u32>) -> vec4<u32> {
    if operation == 0u {
        let lo = a.x + b.x;
        let m = a.y + b.y;
        let hi = m + select(0u, 1u, lo < a.x);
        let carry = select(0u, 1u, m < a.y || hi < m);
        return vec4<u32>(lo, hi, a.z + b.z + carry, 0u);
    }
    if a.w == 0u { return b; }
    if b.w == 0u { return a; }
    let smaller = bitcast<i32>(a.y) < bitcast<i32>(b.y) || (a.y == b.y && a.x < b.x);
    return select(b, a, smaller == (operation == 1u));
}

@compute @workgroup_size(128)
fn main(@builtin(global_invocation_id) id: vec3<u32>,
        @builtin(local_invocation_index) lane: u32,
        @builtin(workgroup_id) group_id: vec3<u32>) {
    var value = vec4<u32>(0u);
    if id.x < arrayLength(&input_data) {
        let n = input_data[id.x];
        value = vec4<u32>(n, select(0u, 0xffffffffu, bitcast<i32>(n.y) < 0), 1u);
    }
    shared_values[lane] = value;
    for (var stride = 64u; stride > 0u; stride = stride / 2u) {
        workgroupBarrier();
        if lane < stride {
            shared_values[lane] = merge(shared_values[lane], shared_values[lane + stride]);
        }
    }
    if lane == 0u { output_data[group_id.x] = shared_values[0]; }
}
