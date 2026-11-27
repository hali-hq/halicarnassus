// Path-trace the Halicarnassus app icon: the Mausoleum at Halicarnassus in
// marble, seen from a 45° three-quarter view and lit from directly overhead,
// composited into a macOS icon tile.
//
// Usage: render-icon <out.png> [size=1024] [samples-per-pixel=512]
// Build: swiftc -O scripts/render-icon.swift -o render-icon   (make-icons.sh does this)
import AppKit
import Foundation
import simd

typealias V = SIMD3<Float>

// MARK: - Random numbers and noise

struct Rng {
    var s: UInt64
    init(seed: UInt64) { s = (seed &+ 1) &* 0x9E37_79B9_7F4A_7C15 | 1 }
    @inline(__always) mutating func next() -> Float {
        s ^= s >> 12; s ^= s << 25; s ^= s >> 27
        return Float((s &* 2_685_821_657_736_338_717) >> 40) / Float(1 << 24)
    }
}

@inline(__always) func hash3(_ x: Int32, _ y: Int32, _ z: Int32) -> Float {
    var h = UInt32(bitPattern: x &* 374_761_393 &+ y &* 668_265_263 &+ z &* 1_440_662_683)
    h = (h ^ (h >> 13)) &* 1_274_126_177
    h ^= h >> 16
    return Float(h & 0xFFFF) / 65535
}

func valueNoise(_ p: V) -> Float {
    let f = p.rounded(.down)
    let t = p - f
    let u = t * t * (3 - 2 * t)
    let x = Int32(f.x), y = Int32(f.y), z = Int32(f.z)
    @inline(__always) func l(_ a: Float, _ b: Float, _ t: Float) -> Float { a + (b - a) * t }
    let c00 = l(hash3(x, y, z), hash3(x + 1, y, z), u.x)
    let c10 = l(hash3(x, y + 1, z), hash3(x + 1, y + 1, z), u.x)
    let c01 = l(hash3(x, y, z + 1), hash3(x + 1, y, z + 1), u.x)
    let c11 = l(hash3(x, y + 1, z + 1), hash3(x + 1, y + 1, z + 1), u.x)
    return l(l(c00, c10, u.y), l(c01, c11, u.y), u.z)
}

func fbm(_ p: V) -> Float {
    var sum: Float = 0, amp: Float = 0.5, q = p
    for _ in 0..<4 { sum += amp * valueNoise(q); q *= 2.03; amp *= 0.5 }
    return sum
}

// MARK: - Scene

/// Masonry pattern cut into a box's vertical faces.
enum Joints { case none, courses, blocks }

struct Prim {
    var isCylinder: Bool
    var lo: V, hi: V          // bounds (for cylinders, their bounding box)
    var cx: Float = 0, cz: Float = 0, r: Float = 0
    var flutes: Float = 0
    var joints: Joints = .none
    var tint = V(repeating: 1)
}

struct RectLight {
    var c: V, u: V, v: V      // centre and half-extent vectors
    var n: V                  // emitting direction
    var emit: V
    var focus: Float          // emission ∝ cos^focus, so the light pools beneath it
    var area: Float { 4 * simd_length(simd_cross(u, v)) }
}

func buildMausoleum() -> [Prim] {
    var prims: [Prim] = []
    var rng = Rng(seed: 7)
    func stoneTint() -> V {
        // Every block is cut from slightly different stone.
        let k = 0.94 + 0.08 * rng.next()
        let warm = 0.03 * (rng.next() - 0.5)
        return V(k + warm, k, k - warm)
    }
    func box(_ x0: Float, _ y0: Float, _ z0: Float, _ x1: Float, _ y1: Float, _ z1: Float,
             _ joints: Joints = .none) {
        prims.append(Prim(isCylinder: false, lo: V(x0, y0, z0), hi: V(x1, y1, z1),
                          joints: joints, tint: stoneTint()))
    }
    func slab(_ hx: Float, _ hz: Float, _ y0: Float, _ y1: Float, _ joints: Joints = .none) {
        box(-hx, y0, -hz, hx, y1, hz, joints)
    }
    func cyl(_ x: Float, _ z: Float, _ y0: Float, _ y1: Float, _ r: Float, flutes: Float = 0) {
        prims.append(Prim(isCylinder: true, lo: V(x - r, y0, z - r), hi: V(x + r, y1, z + r),
                          cx: x, cz: z, r: r, flutes: flutes, tint: stoneTint()))
    }

    // Stepped base.
    slab(5.6, 4.8, 0.00, 0.25, .blocks)
    slab(5.3, 4.5, 0.25, 0.50, .blocks)
    slab(5.0, 4.2, 0.50, 0.75, .blocks)
    // Podium: plinth moulding, coursed masonry, crown mouldings, stylobate.
    slab(4.60, 3.80, 0.75, 0.95)
    slab(4.40, 3.60, 0.95, 3.45, .courses)
    slab(4.55, 3.75, 3.45, 3.60)
    slab(4.70, 3.90, 3.60, 3.75)
    slab(4.45, 3.65, 3.75, 3.90)
    // Cella wall behind the colonnade.
    slab(3.35, 2.55, 3.90, 6.60, .courses)
    // Peristyle: 9 columns along the front and back, 7 along the sides.
    var spots: [(Float, Float)] = []
    for i in 0..<9 { spots += [(-4 + Float(i), 3.2), (-4 + Float(i), -3.2)] }
    for i in 1..<6 { let z = -3.2 + Float(i) * 6.4 / 6; spots += [(4, z), (-4, z)] }
    for (x, z) in spots {
        box(x - 0.36, 3.90, z - 0.36, x + 0.36, 3.98, z + 0.36)  // plinth
        cyl(x, z, 3.98, 4.10, 0.33)                              // torus
        cyl(x, z, 4.10, 6.35, 0.26, flutes: 20)                  // shaft
        cyl(x, z, 6.35, 6.47, 0.34)                              // echinus
        box(x - 0.38, 6.47, z - 0.38, x + 0.38, 6.60, z + 0.38)  // abacus
    }
    // Entablature: architrave, fascia, frieze, bed moulding, cornice.
    slab(4.38, 3.58, 6.60, 6.92)
    slab(4.42, 3.62, 6.92, 6.97)
    slab(4.36, 3.56, 6.97, 7.32)
    slab(4.48, 3.68, 7.32, 7.40)
    slab(4.62, 3.82, 7.40, 7.55)
    // Stepped pyramid roof.
    let steps = 10
    var y: Float = 7.55
    for i in 0..<steps {
        let s = 1 - 0.78 * Float(i) / Float(steps - 1)
        slab(4.3 * s, 3.5 * s, y, y + 0.27, .blocks)
        y += 0.27
    }
    // Pedestal where the quadriga stood.
    slab(0.75, 0.60, y, y + 0.40)
    slab(0.82, 0.67, y + 0.40, y + 0.48)
    return prims
}

// MARK: - BVH (left child is stored right after its parent)

struct Node { var lo: V; var hi: V; var start: Int32; var count: Int32; var right: Int32 }

func buildBVH(_ prims: inout [Prim]) -> [Node] {
    var nodes: [Node] = []
    func build(_ r: Range<Int>) -> Int {
        var lo = V(repeating: .infinity), hi = V(repeating: -.infinity)
        for i in r { lo = simd_min(lo, prims[i].lo); hi = simd_max(hi, prims[i].hi) }
        let idx = nodes.count
        nodes.append(Node(lo: lo, hi: hi, start: Int32(r.lowerBound), count: Int32(r.count), right: -1))
        if r.count <= 3 { return idx }
        let ext = hi - lo
        let axis = ext.x > ext.y ? (ext.x > ext.z ? 0 : 2) : (ext.y > ext.z ? 1 : 2)
        let sorted = prims[r].sorted { $0.lo[axis] + $0.hi[axis] < $1.lo[axis] + $1.hi[axis] }
        prims.replaceSubrange(r, with: sorted)
        let mid = r.lowerBound + r.count / 2
        _ = build(r.lowerBound..<mid)
        let right = build(mid..<r.upperBound)
        nodes[idx].count = 0
        nodes[idx].right = Int32(right)
        return idx
    }
    _ = build(0..<prims.count)
    return nodes
}

// MARK: - Ray intersection

let eps: Float = 1e-4

struct Hit {
    var t: Float
    var n = V(0, 1, 0)
    var prim: Int = -1        // -1 is the floor
}

@inline(__always) func intersect(_ p: Prim, _ o: V, _ d: V, _ inv: V, _ hit: inout Hit, _ idx: Int) {
    if !p.isCylinder {
        let t0 = (p.lo - o) * inv, t1 = (p.hi - o) * inv
        let tmin = simd_min(t0, t1)
        let tn = simd_reduce_max(tmin), tf = simd_reduce_min(simd_max(t0, t1))
        guard tn <= tf, tn > eps, tn < hit.t else { return }
        hit.t = tn; hit.prim = idx
        if tn == tmin.x { hit.n = V(d.x > 0 ? -1 : 1, 0, 0) }
        else if tn == tmin.y { hit.n = V(0, d.y > 0 ? -1 : 1, 0) }
        else { hit.n = V(0, 0, d.z > 0 ? -1 : 1) }
        return
    }
    let dx = o.x - p.cx, dz = o.z - p.cz
    let a = d.x * d.x + d.z * d.z
    let b = dx * d.x + dz * d.z
    let c = dx * dx + dz * dz - p.r * p.r
    let disc = b * b - a * c
    if a > 1e-9 && disc >= 0 {
        let t = (-b - disc.squareRoot()) / a
        if t > eps && t < hit.t {
            let y = o.y + t * d.y
            if y >= p.lo.y && y <= p.hi.y {
                hit.t = t; hit.prim = idx
                hit.n = V(dx + t * d.x, 0, dz + t * d.z) / p.r
            }
        }
    }
    if d.y != 0 {
        let capY = d.y < 0 ? p.hi.y : p.lo.y
        let t = (capY - o.y) / d.y
        if t > eps && t < hit.t {
            let qx = dx + t * d.x, qz = dz + t * d.z
            if qx * qx + qz * qz <= p.r * p.r {
                hit.t = t; hit.prim = idx
                hit.n = V(0, d.y < 0 ? 1 : -1, 0)
            }
        }
    }
}

struct Scene {
    let prims: UnsafeBufferPointer<Prim>
    let nodes: UnsafeBufferPointer<Node>
    let lights: [RectLight]
    let env: V

    func trace(_ o: V, _ d: V, tmax: Float = .infinity) -> Hit {
        var hit = Hit(t: tmax)
        if d.y < 0 {  // the floor, y = 0
            let t = -o.y / d.y
            // Clamped for every render, not just FULL_BLEED: a grazing floor hit far
            // away overflows `Int32(f.x)` in the noise lookup and traps.
            if t > eps && t < min(hit.t, 10_000) { hit.t = t; hit.n = V(0, 1, 0); hit.prim = -1 }
        }
        let inv = 1 / d
        withUnsafeTemporaryAllocation(of: Int32.self, capacity: 64) { stack in
            stack[0] = 0
            var sp = 1
            while sp > 0 {
                sp -= 1
                let ni = Int(stack[sp])
                let node = nodes[ni]
                let t0 = (node.lo - o) * inv, t1 = (node.hi - o) * inv
                let tn = simd_reduce_max(simd_min(t0, t1)), tf = simd_reduce_min(simd_max(t0, t1))
                if tn > tf || tf < 0 || tn > hit.t { continue }
                if node.count > 0 {
                    for i in Int(node.start)..<Int(node.start + node.count) {
                        intersect(prims[i], o, d, inv, &hit, i)
                    }
                } else {
                    stack[sp] = node.right
                    stack[sp + 1] = Int32(ni + 1)
                    sp += 2
                }
            }
        }
        return hit
    }

    func occluded(_ o: V, _ d: V, _ dist: Float) -> Bool {
        trace(o, d, tmax: dist).t < dist
    }
}

// MARK: - Shading

@inline(__always) func fract(_ x: Float) -> Float { x - x.rounded(.down) }

@inline(__always) func basis(_ n: V) -> (V, V) {
    let s: Float = n.z >= 0 ? 1 : -1
    let a = -1 / (s + n.z)
    let b = n.x * n.y * a
    return (V(1 + s * n.x * n.x * a, s * b, -s * n.x), V(b, s + n.y * n.y * a, -n.y))
}

struct Surface { var albedo: V; var n: V; var f0: Float; var rough: Float }

let marble = V(0.86, 0.80, 0.71)

func surface(_ scene: Scene, _ hit: Hit, _ p: V) -> Surface {
    if hit.prim < 0 {
        // Polished dark stone floor.
        let mottling = 0.85 + 0.3 * fbm(p * 0.7)
        return Surface(albedo: V(0.055, 0.05, 0.046) * mottling, n: hit.n, f0: 0.05, rough: 0.07)
    }
    let prim = scene.prims[hit.prim]
    var n = hit.n
    var albedo = marble * prim.tint
    // Marble: soft cloudiness and faint grey veins.
    albedo *= 0.93 + 0.12 * fbm(p * 2.2)
    let vein = abs(sin((p.x * 0.8 + p.y * 1.3 + p.z * 0.6) * 1.7 + fbm(p * 0.9) * 7))
    albedo *= 1 - 0.18 * pow(1 - vein, 14)

    if prim.isCylinder {
        if n.y == 0 && prim.flutes > 0 {
            let theta = atan2(n.z, n.x)
            let tangent = V(-sin(theta), 0, cos(theta))
            let phase = theta * prim.flutes
            n = simd_normalize(n + tangent * (0.45 * sin(phase)))
            albedo *= 0.86 + 0.14 * (0.5 + 0.5 * cos(phase))
        }
    } else {
        // Slightly eased arrises catch the light along every edge.
        let bevel: Float = 0.045
        var bent = n
        for axis in 0..<3 where n[axis] == 0 {
            let dLo = p[axis] - prim.lo[axis], dHi = prim.hi[axis] - p[axis]
            if dLo < bevel { bent[axis] -= 1 - dLo / bevel }
            if dHi < bevel { bent[axis] += 1 - dHi / bevel }
        }
        n = simd_normalize(bent)

        // Masonry joints on vertical faces.
        if prim.joints != .none && hit.n.y == 0 {
            let along = hit.n.x != 0 ? p.z : p.x
            let w: Float = 0.016
            var groove = false
            var course: Float = 0
            if prim.joints == .courses {
                let h: Float = 0.5
                let fy = (p.y - prim.lo.y) / h
                course = fy.rounded(.down)
                let f = fract(fy)
                groove = f < w / h || f > 1 - w / h
                let len: Float = 1.15
                let fu = fract((along + course.truncatingRemainder(dividingBy: 2) * len * 0.5) / len)
                groove = groove || fu < w / len || fu > 1 - w / len
            } else {
                let len: Float = 0.85
                course = (prim.lo.y / 0.25).rounded()
                let fu = fract((along + course.truncatingRemainder(dividingBy: 2) * len * 0.5) / len)
                groove = fu < w / len || fu > 1 - w / len
            }
            if groove { albedo *= 0.72 }
        }
    }
    return Surface(albedo: simd_min(albedo, V(repeating: 0.95)), n: n, f0: 0.04, rough: 0.32)
}

func radiance(_ scene: Scene, _ origin: V, _ dir: V, _ rng: inout Rng) -> V {
    var o = origin, d = dir
    var throughput = V(repeating: 1), sum = V(repeating: 0)
    for depth in 0..<7 {
        let hit = scene.trace(o, d)
        if depth == 0 && haze > 0 {
            // Single scattering in a faint haze, so the overhead light shows as a shaft.
            let len = min(hit.t, 90)
            let x = o + d * (len * rng.next())
            let l = scene.lights[0]
            let q = l.c + l.u * (2 * rng.next() - 1) + l.v * (2 * rng.next() - 1)
            var wi = q - x
            let dist2 = simd_length_squared(wi)
            let dist = dist2.squareRoot()
            wi /= dist
            let cl = simd_dot(l.n, -wi)
            if cl > 0 && !scene.occluded(x, wi, dist) {
                let ls = l.emit * pow(cl, l.focus) * (cl / dist2 * l.area / (4 * Float.pi))
                sum += throughput * ls * (haze * len)
            }
        }
        if hit.t == .infinity { return sum + throughput * scene.env }
        if fullBleed && depth == 0 && hit.prim < 0 && hit.t > 70 {
            let u = min((hit.t - 70) / 90, 1)
            if rng.next() < u * u * (3 - 2 * u) { return sum + throughput * scene.env }
        }

        let p = o + d * hit.t
        let ng = hit.n
        let s = surface(scene, hit, p)
        let ns = simd_dot(s.n, -d) > 0 ? s.n : ng
        let cosI = max(simd_dot(ns, -d), 0)
        let fresnel = s.f0 + (1 - s.f0) * pow(1 - cosI, 5)
        let offset = p + ng * 1e-3

        // Direct light from every lamp, through both the diffuse body and the glossy coat.
        for l in scene.lights {
            let q = l.c + l.u * (2 * rng.next() - 1) + l.v * (2 * rng.next() - 1)
            var wi = q - p
            let dist2 = simd_length_squared(wi)
            let dist = dist2.squareRoot()
            wi /= dist
            let cs = simd_dot(ns, wi), cl = simd_dot(l.n, -wi)
            if cs <= 0 || cl <= 0 || simd_dot(ng, wi) <= 0 { continue }
            if scene.occluded(offset, wi, dist) { continue }
            let h = simd_normalize(wi - d)
            let a2 = s.rough * s.rough
            let ch = max(simd_dot(ns, h), 0)
            let denom = ch * ch * (a2 - 1) + 1
            let ggx = a2 / (Float.pi * denom * denom)
            let fh = s.f0 + (1 - s.f0) * pow(1 - max(simd_dot(wi, h), 0), 5)
            let spec = fh * ggx / (4 * max(cosI, 0.05) * cs)
            let brdf = s.albedo * ((1 - fresnel) / Float.pi) + V(repeating: spec)
            sum += throughput * brdf * l.emit * pow(cl, l.focus) * (cs * cl / dist2 * l.area)
        }

        // Indirect light: follow either the glossy coat or the diffuse body.
        if rng.next() < fresnel {
            let u1 = rng.next(), u2 = rng.next()
            let theta = atan(s.rough * (u1 / max(1 - u1, 1e-6)).squareRoot())
            let phi = 2 * Float.pi * u2
            let (t, b) = basis(ns)
            let h = t * (sin(theta) * cos(phi)) + b * (sin(theta) * sin(phi)) + ns * cos(theta)
            d = d - 2 * simd_dot(d, h) * h
            if simd_dot(d, ng) <= 0 { break }
        } else {
            let r1 = rng.next(), r2 = rng.next()
            let (t, b) = basis(ns)
            let sr = r1.squareRoot(), phi = 2 * Float.pi * r2
            d = simd_normalize(t * (sr * cos(phi)) + b * (sr * sin(phi)) + ns * (1 - r1).squareRoot())
            if simd_dot(d, ng) <= 0 { break }
            throughput *= s.albedo
        }
        o = offset
        if depth >= 2 {
            let keep = min(max(throughput.max(), 0.05), 0.95)
            if rng.next() > keep { break }
            throughput /= keep
        }
    }
    return sum
}

// MARK: - Camera, tile and output

@inline(__always) func aces(_ x: V) -> V {
    simd_clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), V(repeating: 0), V(repeating: 1))
}

@inline(__always) func srgb(_ c: Float) -> Float {
    c <= 0.0031308 ? 12.92 * c : 1.055 * pow(c, 1 / 2.4) - 0.055
}

/// Signed distance to the icon tile (Apple's 824pt rounded square on a 1024pt canvas).
@inline(__always) func tileDistance(_ x: Float, _ y: Float, _ scale: Float) -> Float {
    let half = 412 * scale, radius = 185 * scale
    let qx = abs(x - 512 * scale) - (half - radius), qy = abs(y - 512 * scale) - (half - radius)
    let outside = (max(qx, 0) * max(qx, 0) + max(qy, 0) * max(qy, 0)).squareRoot()
    return outside + min(max(qx, qy), 0) - radius
}

let args = CommandLine.arguments
guard args.count >= 2 else {
    FileHandle.standardError.write("usage: render-icon <out.png> [size=1024] [spp=512]\n".data(using: .utf8)!)
    exit(1)
}
let size = args.count > 2 ? Int(args[2]) ?? 1024 : 1024
let spp = args.count > 3 ? Int(args[3]) ?? 512 : 512

var prims = buildMausoleum()
let nodes = buildBVH(&prims)

// LIGHT=pale-blue lights it in a pale blue instead of warm: Halicarnassium's
// icon (the copy built from source), the same temple told apart at a glance.
let paleBlue = ProcessInfo.processInfo.environment["LIGHT"] == "pale-blue"
let warm = paleBlue ? V(0.50, 0.72, 1.05) : V(1.0, 0.84, 0.66)
let lights = [
    // Key: a broad warm light overhead, a little towards the front face.
    RectLight(c: V(1.5, 24, 8), u: V(6, 0, 0), v: V(0, 0, 6), n: V(0, -1, 0),
              emit: warm * 13, focus: 6),
    // Soft fill from the camera side to keep the shaded faces readable.
    RectLight(c: V(22, 9, 22), u: V(6, 0, -6), v: V(0, 5, 0), n: simd_normalize(V(-1, -0.25, -1)),
              emit: V(0.9, 0.85, 0.8) * 0.09, focus: 1),
    // Faint cool kicker from behind so the silhouette separates from the dark.
    RectLight(c: V(-16, 10, -18), u: V(3, 0, -3) * 0.8, v: V(0, 4, 0) * 0.8,
              n: simd_normalize(V(16, -3, 18)), emit: V(0.55, 0.65, 0.9) * 1.6, focus: 1),
]

let yaw: Float = 45 * .pi / 180, elevation: Float = 14 * .pi / 180, distance: Float = 41
let target = V(0, 4.25, 0)
let eye = target + distance * V(cos(elevation) * sin(yaw), sin(elevation), cos(elevation) * cos(yaw))
let forward = simd_normalize(target - eye)
let right = simd_normalize(simd_cross(forward, V(0, 1, 0)))
let up = simd_cross(right, forward)
let tanHalf = tan(Float(13) * .pi / 180)
let exposure: Float = 1.1
let haze = Float(ProcessInfo.processInfo.environment["HAZE"] ?? "") ?? 0.0012

let scale = Float(size) / 1024
let fullBleed = ProcessInfo.processInfo.environment["FULL_BLEED"] == "1"
let tileFrac = Float(ProcessInfo.processInfo.environment["TILE_FRAC"] ?? "") ?? (824.0 / 1024.0)
let tileSize = fullBleed ? Float(size) * tileFrac : 824 * scale
let tileOrigin = fullBleed ? (Float(size) - tileSize) * 0.5 : 100 * scale
let pixels = UnsafeMutablePointer<UInt8>.allocate(capacity: size * size * 4)
let start = Date()

prims.withUnsafeBufferPointer { primBuf in
    nodes.withUnsafeBufferPointer { nodeBuf in
        let scene = Scene(prims: primBuf, nodes: nodeBuf, lights: lights, env: V(0.004, 0.0045, 0.006))
        DispatchQueue.concurrentPerform(iterations: size) { row in
            var rng = Rng(seed: UInt64(row) &* 7919 &+ 1)
            for col in 0..<size {
                let px = Float(col) + 0.5, py = Float(row) + 0.5
                let dist = fullBleed ? -1000.0 : tileDistance(px, py, scale)
                let coverage: Float = fullBleed ? 1 : min(max(0.5 - dist, 0), 1)
                var rgb = V(repeating: 0)
                if coverage > 0 {
                    var acc = V(repeating: 0)
                    for _ in 0..<spp {
                        let sx = Float(col) + rng.next(), sy = Float(row) + rng.next()
                        let u = (sx - tileOrigin) / tileSize * 2 - 1
                        let v = 1 - (sy - tileOrigin) / tileSize * 2
                        let d = simd_normalize(forward + right * (u * tanHalf) + up * (v * tanHalf))
                        let l = radiance(scene, eye, d, &rng)
                        if l.x.isFinite && l.y.isFinite && l.z.isFinite {
                            acc += simd_min(simd_max(l, V(repeating: 0)), V(repeating: 20))  // tame fireflies
                        }
                    }
                    rgb = aces(acc / Float(spp) * exposure)
                    rgb = V(srgb(rgb.x), srgb(rgb.y), srgb(rgb.z))
                    if !fullBleed {
                        // A hairline highlight just inside the tile edge.
                        let rim = max(0, 1 - abs(dist + 1.5 * scale) / (1.2 * max(scale, 0.5))) * 0.07
                        rgb += (V(repeating: 1) - rgb) * rim
                    }
                }
                let i = (row * size + col) * 4
                for (k, c) in [rgb.x, rgb.y, rgb.z].enumerated() {
                    let dither = (rng.next() - 0.5) / 255
                    pixels[i + k] = UInt8(min(max((c * coverage + dither) * 255, 0), 255).rounded())
                }
                pixels[i + 3] = UInt8((coverage * 255).rounded())
            }
        }
    }
}

guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
    bytesPerRow: size * 4, bitsPerPixel: 32),
    let data = rep.bitmapData
else { exit(1) }
data.update(from: pixels, count: size * size * 4)
guard let png = rep.representation(using: .png, properties: [:]) else { exit(1) }
try png.write(to: URL(fileURLWithPath: args[1]))
print(String(format: "rendered %dpx at %d spp in %.1fs", size, spp, Date().timeIntervalSince(start)))
