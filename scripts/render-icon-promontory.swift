// GPU path-tracer (Apple Metal + hardware ray tracing) for Halicarnassus promontory
// icon variants:
//   PRESET=golden-hour (default): low westerly sunset sun, deep sapphire-to-amber sky, backlit clouds
//   PRESET=midday:                high easterly sun, deep Aegean sky, 3D volumetric bubbly cumulus clouds
//   PRESET=night:                 starlit midnight sky, silver moonlight, warm amber colonnade torchlight
//   PRESET=storm:                 brooding 3D thunderheads, forked lightning bolt, wet rain-slicked stone
//
// Usage: render-icon-promontory <out.png> [size=1024] [spp=1024]
// Build: swiftc -O scripts/render-icon-promontory.swift -o render-icon-promontory
import AppKit
import Foundation
import Metal
import simd

typealias V = SIMD3<Float>
typealias V4 = SIMD4<Float>

// MARK: - CPU-side noise & geometry builders (run once in ~0.06s, uploaded to GPU)

struct Rng {
    var s: UInt64
    init(seed: UInt64) { s = (seed &+ 1) &* 0x9E37_79B9_7F4A_7C15 | 1 }
    @inline(__always) mutating func next() -> Float {
        s ^= s >> 12; s ^= s << 25; s ^= s >> 27
        return Float((s &* 2_685_821_657_736_338_717) >> 40) / Float(1 << 24)
    }
}

@inline(__always) func fract(_ x: Float) -> Float { x - x.rounded(.down) }
@inline(__always) func clamp(_ x: Float, _ lo: Float, _ hi: Float) -> Float { min(max(x, lo), hi) }
@inline(__always) func smoothstep(_ a: Float, _ b: Float, _ x: Float) -> Float {
    let t = clamp((x - a) / (b - a), 0, 1)
    return t * t * (3 - 2 * t)
}
@inline(__always) func mix(_ a: Float, _ b: Float, _ t: Float) -> Float { a + (b - a) * t }
@inline(__always) func mix(_ a: V, _ b: V, _ t: Float) -> V { a + (b - a) * t }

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
    let c00 = mix(hash3(x, y, z), hash3(x + 1, y, z), u.x)
    let c10 = mix(hash3(x, y + 1, z), hash3(x + 1, y + 1, z), u.x)
    let c01 = mix(hash3(x, y, z + 1), hash3(x + 1, y, z + 1), u.x)
    let c11 = mix(hash3(x, y + 1, z + 1), hash3(x + 1, y + 1, z + 1), u.x)
    return mix(mix(c00, c10, u.y), mix(c01, c11, u.y), u.z)
}

func fbm(_ p: V, octaves: Int = 4) -> Float {
    var sum: Float = 0, amp: Float = 0.5, q = p
    for _ in 0..<octaves {
        sum += amp * valueNoise(q)
        q = V(q.x * 1.64 - q.z * 1.21, q.y * 2.03, q.x * 1.21 + q.z * 1.64) + V(13.7, 7.1, 19.3)
        amp *= 0.5
    }
    return sum
}

func ridgedFbm(_ p: V, octaves: Int = 5) -> Float {
    var sum: Float = 0, amp: Float = 0.5, weight: Float = 1.0, q = p
    for _ in 0..<octaves {
        var n = 1.0 - abs(2.0 * valueNoise(q) - 1.0)
        n = n * n * weight
        weight = clamp(n * 1.85, 0.15, 1.0)
        sum += n * amp
        q = V(q.x * 1.68 - q.z * 1.18, q.y * 2.05, q.x * 1.18 + q.z * 1.68) + V(5.3, 11.7, 3.1)
        amp *= 0.5
    }
    return sum
}

// MARK: - GPU-aligned data structs

struct GPUPrim {
    var loFlags: V4     // xyz = lo, w = isCylinder (0 or 1)
    var hiFlags: V4     // xyz = hi, w = isFoundation (0 or 1)
    var cyl: V4         // x = cx, y = cz, z = r, w = flutes
    var tintJoints: V4  // xyz = tint, w = joints (0=none, 1=courses, 2=blocks)
}

struct GPUNode {
    var loX: Float; var loY: Float; var loZ: Float; var start: Int32
    var hiX: Float; var hiY: Float; var hiZ: Float; var countOrRight: Int32
}

struct GPUParams {
    var eye: V4
    var forward: V4
    var right: V4
    var up: V4
    var sunDir: V4       // xyz = sunDir, w = sunAngularRadius
    var sunColor: V4     // xyz = sunColor, w = exposure
    var tile: V4         // x = scale, y = tileOrigin, z = tileSize, w = tanHalf
    var size: UInt32
    var sppTotal: UInt32
    var sppStart: UInt32
    var sppBatch: UInt32
    var lutW: UInt32
    var lutH: UInt32
    var preset: UInt32   // 0 = golden-hour, 1 = midday, 2 = night, 3 = storm
    var fullBleed: UInt32 = 0
}

// MARK: - Mausoleum geometry & BVH

enum Joints: Float { case none = 0, courses = 1, blocks = 2 }

func buildMausoleum() -> [GPUPrim] {
    var prims: [GPUPrim] = []
    var rng = Rng(seed: 7)
    func stoneTint() -> V {
        let k = 0.93 + 0.09 * rng.next()
        let warm = 0.035 * (rng.next() - 0.5)
        return V(k + warm, k, k - warm)
    }
    func box(_ x0: Float, _ y0: Float, _ z0: Float, _ x1: Float, _ y1: Float, _ z1: Float,
             _ joints: Joints = .none, foundation: Bool = false) {
        let t = stoneTint()
        prims.append(GPUPrim(
            loFlags: V4(x0, y0, z0, 0),
            hiFlags: V4(x1, y1, z1, foundation ? 1 : 0),
            cyl: V4(0, 0, 0, 0),
            tintJoints: V4(t.x, t.y, t.z, joints.rawValue)
        ))
    }
    func slab(_ hx: Float, _ hz: Float, _ y0: Float, _ y1: Float, _ joints: Joints = .none, foundation: Bool = false) {
        box(-hx, y0, -hz, hx, y1, hz, joints, foundation: foundation)
    }
    func cyl(_ x: Float, _ z: Float, _ y0: Float, _ y1: Float, _ r: Float, flutes: Float = 0) {
        let t = stoneTint()
        prims.append(GPUPrim(
            loFlags: V4(x - r, y0, z - r, 1),
            hiFlags: V4(x + r, y1, z + r, 0),
            cyl: V4(x, z, r, flutes),
            tintJoints: V4(t.x, t.y, t.z, 0)
        ))
    }

    slab(5.86, 5.06, -1.75, 0.01, .courses, foundation: true)
    slab(5.6, 4.8, 0.00, 0.25, .blocks)
    slab(5.3, 4.5, 0.25, 0.50, .blocks)
    slab(5.0, 4.2, 0.50, 0.75, .blocks)
    slab(4.60, 3.80, 0.75, 0.95)
    slab(4.40, 3.60, 0.95, 3.45, .courses)
    slab(4.55, 3.75, 3.45, 3.60)
    slab(4.70, 3.90, 3.60, 3.75)
    slab(4.45, 3.65, 3.75, 3.90)
    slab(3.35, 2.55, 3.90, 6.60, .courses)
    var spots: [(Float, Float)] = []
    for i in 0..<9 { spots += [(-4 + Float(i), 3.2), (-4 + Float(i), -3.2)] }
    for i in 1..<6 { let z = -3.2 + Float(i) * 6.4 / 6; spots += [(4, z), (-4, z)] }
    for (x, z) in spots {
        box(x - 0.36, 3.90, z - 0.36, x + 0.36, 3.98, z + 0.36)
        cyl(x, z, 3.98, 4.10, 0.33)
        cyl(x, z, 4.10, 6.35, 0.26, flutes: 20)
        cyl(x, z, 6.35, 6.47, 0.34)
        box(x - 0.38, 6.47, z - 0.38, x + 0.38, 6.60, z + 0.38)
    }
    slab(4.38, 3.58, 6.60, 6.92)
    slab(4.42, 3.62, 6.92, 6.97)
    slab(4.36, 3.56, 6.97, 7.32)
    slab(4.48, 3.68, 7.32, 7.40)
    slab(4.62, 3.82, 7.40, 7.55)
    let steps = 10
    var y: Float = 7.55
    for i in 0..<steps {
        let s = 1 - 0.78 * Float(i) / Float(steps - 1)
        slab(4.3 * s, 3.5 * s, y, y + 0.27, .blocks)
        y += 0.27
    }
    slab(0.75, 0.60, y, y + 0.40)
    slab(0.82, 0.67, y + 0.40, y + 0.48)
    return prims
}

func buildPrimBVH(_ prims: inout [GPUPrim]) -> [GPUNode] {
    var nodes: [GPUNode] = []
    func build(_ r: Range<Int>) -> Int {
        var lo = V(repeating: .infinity), hi = V(repeating: -.infinity)
        for i in r {
            let pLo = V(prims[i].loFlags.x, prims[i].loFlags.y, prims[i].loFlags.z)
            let pHi = V(prims[i].hiFlags.x, prims[i].hiFlags.y, prims[i].hiFlags.z)
            lo = simd_min(lo, pLo); hi = simd_max(hi, pHi)
        }
        let idx = nodes.count
        nodes.append(GPUNode(loX: lo.x, loY: lo.y, loZ: lo.z, start: Int32(r.lowerBound),
                             hiX: hi.x, hiY: hi.y, hiZ: hi.z, countOrRight: Int32(r.count)))
        if r.count <= 3 { return idx }
        let ext = hi - lo
        let axis = ext.x > ext.y ? (ext.x > ext.z ? 0 : 2) : (ext.y > ext.z ? 1 : 2)
        let sorted = prims[r].sorted { $0.loFlags[axis] + $0.hiFlags[axis] < $1.loFlags[axis] + $1.hiFlags[axis] }
        prims.replaceSubrange(r, with: sorted)
        let mid = r.lowerBound + r.count / 2
        _ = build(r.lowerBound..<mid)
        let right = build(mid..<r.upperBound)
        nodes[idx].countOrRight = -Int32(right)
        return idx
    }
    _ = build(0..<prims.count)
    return nodes
}

// MARK: - High-Resolution Craggy Limestone Promontory

func promontoryHeight(_ x: Float, _ z: Float) -> Float {
    let qx = max(abs(x) - 5.45, 0)
    let qz = max(abs(z) - 4.65, 0)
    let dRect = (qx * qx + qz * qz).squareRoot()

    let ang = atan2(z, x)
    let leftRidge = exp(-pow(ang - 2.38, 2) / 0.45) * 0.48
    let frontProw = exp(-pow(ang - 0.76, 2) / 0.18) * 0.28
    let rightFlank = exp(-pow(ang + 0.62, 2) / 0.42) * 0.34
    let backShoulder = exp(-pow(ang + 2.35, 2) / 0.85) * 0.35
    let directional = 1.0 - 0.36 * (leftRidge + frontProw + rightFlank + backShoulder)

    let warp = (ridgedFbm(V(x * 0.10, 0.4, z * 0.10), octaves: 4) - 0.44) * 2.8
    let d = max(dRect * directional + warp * smoothstep(0.35, 3.0, dRect), 0)

    let edgeBlend = smoothstep(0.35, 2.5, d)
    var h = -0.20 - 0.80 * pow(max(d - 0.30, 0), 1.24)

    let dip = 0.065 * x - 0.04 * z
    let strataH = (h + dip) * 0.66
    let f = fract(strataH)
    let bench = floor(strataH) + smoothstep(0.16, 0.46, f)
    h = mix(h, bench / 0.66 - dip, 0.48 * edgeBlend)

    let crag1 = ridgedFbm(V(x * 0.17, h * 0.11, z * 0.17), octaves: 5)
    let crag2 = ridgedFbm(V(x * 0.48 + 4.1, h * 0.28, z * 0.48 - 2.7), octaves: 4)
    let crag3 = ridgedFbm(V(x * 1.35 - 2.3, h * 0.75, z * 1.35 + 5.1), octaves: 3)
    let disp = ((crag1 - 0.46) * 3.8 + (crag2 - 0.45) * 1.25 + (crag3 - 0.45) * 0.35) * smoothstep(0.55, 3.2, dRect)
    h += disp

    let underTemple = 1.0 - smoothstep(0.0, 1.05, dRect)
    h = mix(h, -0.24, underTemple)
    return h
}

func appendFracturedCrag(
    vertsOut: inout [V4],
    normsOut: inout [V4],
    center: V,
    scale: V,
    yaw: Float,
    tiltX: Float,
    tiltZ: Float,
    seed: UInt64,
    nu: Int,
    nv: Int
) {
    let cy = cos(yaw), sy = sin(yaw)
    let cx = cos(tiltX), sx = sin(tiltX)
    let cz = cos(tiltZ), sz = sin(tiltZ)

    var rng = Rng(seed: seed &* 1013 &+ 17)
    var planes: [(V, Float)] = []
    planes.append((simd_normalize(V(0.12 * (rng.next() - 0.5), 1.0, 0.12 * (rng.next() - 0.5))), 0.64 + 0.10 * rng.next()))
    for _ in 0..<9 {
        let a = rng.next() * 2 * .pi
        let elev = (rng.next() - 0.35) * 0.95
        let n = simd_normalize(V(cos(elev) * cos(a), sin(elev), cos(elev) * sin(a)))
        let d = 0.62 + 0.28 * rng.next()
        planes.append((n, d))
    }

    let fseed = Float(seed)
    func xform(_ p: V) -> V {
        var rMax: Float = 1.15
        for (pn, pd) in planes {
            let denom = simd_dot(p, pn)
            if denom > 0.08 {
                let t = pd / denom
                let k: Float = 0.042
                let h = max(k - abs(rMax - t), 0) / k
                rMax = min(rMax, t) - h * h * k * 0.25
            }
        }
        var q = p * rMax
        let yNorm = clamp(q.y, -1, 1)
        let taper = 1.0 - 0.08 * max(yNorm, 0) + 0.22 * max(-yNorm, 0)
        q.x *= taper; q.z *= taper
        q *= scale

        let sp = q * 0.36 + V(fseed * 7.3, fseed * 3.1, fseed * 11.9)
        let ridge1 = ridgedFbm(sp * 1.05, octaves: 4)
        let ridge2 = ridgedFbm(sp * 2.6 + V(3.7, 1.2, 6.4), octaves: 4)
        let ridge3 = ridgedFbm(sp * 6.4 - V(1.9, 5.3, 2.8), octaves: 3)
        let yBed = q.y * 2.3 + fbm(sp * 0.7, octaves: 3) * 1.45 + fseed
        let ledge = (smoothstep(0.08, 0.28, fract(yBed)) - 0.5) * 0.26
                  + (smoothstep(0.10, 0.30, fract(yBed * 2.7 + 0.4)) - 0.5) * 0.075
        let horizDir = simd_length(V(p.x, 0, p.z)) > 1e-4 ? simd_normalize(V(p.x, 0, p.z)) : V(1, 0, 0)
        let disp = (ridge1 - 0.48) * 0.62 + (ridge2 - 0.45) * 0.26 + (ridge3 - 0.45) * 0.095
        q += p * disp + horizDir * ledge

        let r1 = V(q.x * cz - q.y * sz, q.x * sz + q.y * cz, q.z)
        let r2 = V(r1.x, r1.y * cx - r1.z * sx, r1.y * sx + r1.z * cx)
        let r3 = V(r2.x * cy + r2.z * sy, r2.y, -r2.x * sy + r2.z * cy)
        return center + r3
    }

    var verts: [V] = []
    verts.reserveCapacity((nv + 1) * nu)
    for j in 0...nv {
        let phi = Float(j) / Float(nv) * .pi
        let sp = sin(phi), cp = cos(phi)
        for i in 0..<nu {
            let theta = Float(i) / Float(nu) * 2 * .pi
            verts.append(xform(V(sp * cos(theta), cp, sp * sin(theta))))
        }
    }

    var idx: [(Int, Int, Int)] = []
    idx.reserveCapacity(nu * nv * 2)
    for j in 0..<nv {
        for i in 0..<nu {
            let i1 = (i + 1) % nu
            let a = j * nu + i, b = j * nu + i1
            let c = (j + 1) * nu + i, d = (j + 1) * nu + i1
            if j > 0 { idx.append((a, c, b)) }
            if j < nv - 1 { idx.append((b, c, d)) }
        }
    }

    var norms = [V](repeating: V(repeating: 0), count: verts.count)
    for (a, b, c) in idx {
        let fn = simd_cross(verts[b] - verts[a], verts[c] - verts[a])
        norms[a] += fn; norms[b] += fn; norms[c] += fn
    }
    for i in 0..<norms.count {
        let l = simd_length(norms[i])
        norms[i] = l > 1e-8 ? norms[i] / l : V(0, 1, 0)
    }

    for (a, b, c) in idx {
        let v0 = verts[a], v1 = verts[b], v2 = verts[c]
        let e1 = v1 - v0, e2 = v2 - v0
        if simd_length_squared(simd_cross(e1, e2)) < 1e-10 { continue }
        let fn = simd_normalize(simd_cross(e1, e2))
        let n0 = simd_normalize(mix(norms[a], fn, 0.16))
        let n1 = simd_normalize(mix(norms[b], fn, 0.16))
        let n2 = simd_normalize(mix(norms[c], fn, 0.16))
        vertsOut.append(V4(v0.x, v0.y, v0.z, 0))
        vertsOut.append(V4(v1.x, v1.y, v1.z, 0))
        vertsOut.append(V4(v2.x, v2.y, v2.z, 0))
        normsOut.append(V4(n0.x, n0.y, n0.z, 0))
        normsOut.append(V4(n1.x, n1.y, n1.z, 0))
        normsOut.append(V4(n2.x, n2.y, n2.z, 0))
    }
}

func buildPromontoryBuffers() -> ([V4], [V4]) {
    let n = 260
    var coords = [Float](repeating: 0, count: n + 1)
    for i in 0...n {
        let t = Float(i) / Float(n) * 2 - 1
        let s: Float = t >= 0 ? 1 : -1
        let a = abs(t)
        coords[i] = s * (12.5 * a + 35.5 * a * a * a)
    }

    let stride = n + 1
    var verts = [V](repeating: V(repeating: 0), count: stride * stride)
    for j in 0...n {
        let z = coords[j]
        for i in 0...n {
            let x = coords[i]
            verts[j * stride + i] = V(x, promontoryHeight(x, z), z)
        }
    }

    var norms = [V](repeating: V(repeating: 0), count: verts.count)
    for j in 0..<n {
        for i in 0..<n {
            let a = j * stride + i, b = a + 1, c = a + stride, d = c + 1
            let fn1 = simd_cross(verts[c] - verts[a], verts[b] - verts[a])
            norms[a] += fn1; norms[c] += fn1; norms[b] += fn1
            let fn2 = simd_cross(verts[c] - verts[b], verts[d] - verts[b])
            norms[b] += fn2; norms[c] += fn2; norms[d] += fn2
        }
    }
    for i in 0..<norms.count {
        let l = simd_length(norms[i])
        norms[i] = l > 1e-8 ? norms[i] / l : V(0, 1, 0)
    }

    var vertsOut: [V4] = []
    var normsOut: [V4] = []
    vertsOut.reserveCapacity((n * n * 2 + 160_000) * 3)
    normsOut.reserveCapacity((n * n * 2 + 160_000) * 3)

    func addTri(_ i0: Int, _ i1: Int, _ i2: Int) {
        let v0 = verts[i0], v1 = verts[i1], v2 = verts[i2]
        let fn = simd_normalize(simd_cross(v1 - v0, v2 - v0))
        let n0 = simd_normalize(mix(norms[i0], fn, 0.14))
        let n1 = simd_normalize(mix(norms[i1], fn, 0.14))
        let n2 = simd_normalize(mix(norms[i2], fn, 0.14))
        vertsOut.append(V4(v0.x, v0.y, v0.z, 0))
        vertsOut.append(V4(v1.x, v1.y, v1.z, 0))
        vertsOut.append(V4(v2.x, v2.y, v2.z, 0))
        normsOut.append(V4(n0.x, n0.y, n0.z, 0))
        normsOut.append(V4(n1.x, n1.y, n1.z, 0))
        normsOut.append(V4(n2.x, n2.y, n2.z, 0))
    }

    for j in 0..<n {
        for i in 0..<n {
            let a = j * stride + i, b = a + 1, c = a + stride, d = c + 1
            if (i + j) & 1 == 0 {
                addTri(a, c, b); addTri(b, c, d)
            } else {
                addTri(a, c, d); addTri(a, d, b)
            }
        }
    }

    let crags: [(V, V, Float, Float, Float, UInt64, Int, Int)] = [
        (V(5.6, -2.5, 5.1), V(3.8, 3.0, 3.3), 0.68, 0.06, -0.05, 11, 84, 58),
        (V(7.6, -5.0, 6.7), V(4.6, 4.0, 3.8), 0.38, -0.04, 0.06, 23, 84, 58),
        (V(2.7, -3.2, 6.9), V(4.1, 3.1, 3.1), 1.05, 0.04, 0.03, 37, 84, 58),
        (V(-1.7, -2.5, 6.5), V(4.3, 2.9, 3.2), -0.35, 0.03, -0.05, 49, 84, 58),
        (V(-5.4, -2.3, 5.7), V(4.0, 2.7, 3.5), 0.25, -0.05, 0.04, 54, 76, 52),
        (V(-8.4, -4.0, 6.9), V(5.2, 3.8, 4.0), 0.85, 0.04, -0.06, 62, 72, 48),
        (V(-3.4, -5.6, 9.4), V(5.4, 4.3, 4.1), -0.55, 0.05, 0.05, 78, 76, 52),
        (V(-10.8, -5.8, 4.1), V(5.1, 4.0, 4.5), 1.35, -0.03, 0.06, 85, 64, 44),
        (V(7.1, -2.5, 1.1), V(3.7, 3.1, 3.9), -0.22, 0.05, -0.04, 93, 76, 52),
        (V(7.5, -2.9, -3.3), V(3.9, 3.2, 3.6), 0.55, -0.05, 0.03, 107, 72, 48),
        (V(10.0, -5.6, -1.1), V(5.0, 4.5, 4.5), 1.20, 0.04, -0.07, 114, 72, 48),
        (V(6.5, -5.8, -6.7), V(4.5, 3.9, 4.2), -0.78, -0.04, 0.05, 121, 60, 40),
        (V(0.8, -6.9, 10.6), V(6.0, 4.6, 4.3), 0.30, 0.03, -0.05, 136, 92, 64),
        (V(6.8, -7.8, 10.2), V(5.8, 5.0, 4.8), -0.45, -0.05, 0.04, 142, 92, 64),
        (V(11.2, -8.2, 5.0), V(5.4, 5.0, 5.0), 0.90, 0.04, -0.03, 158, 76, 52),
        (V(-6.8, -0.9, 3.6), V(1.8, 1.0, 1.5), 0.5, 0.03, -0.04, 164, 44, 30),
        (V(6.6, -1.0, 3.4), V(1.7, 1.0, 1.5), 1.2, -0.03, 0.04, 179, 44, 30),
        (V(0.4, -1.1, 6.1), V(2.1, 1.0, 1.4), -0.3, 0.02, 0.03, 182, 48, 32),
        (V(-3.6, -1.0, 5.7), V(1.4, 0.72, 1.2), 0.85, -0.04, 0.05, 195, 40, 28),
        (V(3.8, -1.2, 5.8), V(1.3, 0.75, 1.1), -0.75, 0.05, -0.03, 207, 40, 28),
        (V(6.3, -1.3, -0.6), V(1.5, 0.80, 1.3), 0.35, -0.02, 0.06, 219, 40, 28),
        (V(-0.8, -3.5, 8.2), V(1.6, 0.95, 1.3), 1.45, 0.06, -0.04, 231, 44, 30),
        (V(4.5, -4.4, 8.0), V(1.8, 1.05, 1.4), -0.95, -0.05, 0.04, 243, 44, 30),
    ]
    for (c, s, yaw, tx, tz, seed, nu, nv) in crags {
        appendFracturedCrag(vertsOut: &vertsOut, normsOut: &normsOut,
                            center: c, scale: s, yaw: yaw, tiltX: tx, tiltZ: tz, seed: seed, nu: nu, nv: nv)
    }

    return (vertsOut, normsOut)
}

enum Preset: UInt32 {
    case goldenHour = 0
    case midday = 1
    case night = 2
    case storm = 3
}

func computeSunColor(sunDir: V, preset: Preset) -> V {
    switch preset {
    case .night:
        // Cool silvery-blue full moonlight
        return V(0.50, 0.66, 1.05) * 1.45
    case .storm:
        // Stark electric blue-white lightning flash from the left storm strike
        return V(0.68, 0.84, 1.35) * 6.8
    case .goldenHour, .midday:
        let rEarth: Float = 6_360_000, rAtm: Float = 6_420_000
        let betaR = V(5.5e-6, 13.8e-6, 36.0e-6)
        let betaM = V(16.0e-6, 16.0e-6, 16.0e-6)
        let betaO3 = V(0.65e-6, 1.88e-6, 0.085e-6) * 1.35
        let o = V(0, rEarth + 300, 0)
        let b = simd_dot(o, sunDir)
        let c = simd_dot(o, o) - rAtm * rAtm
        let tMax = -b + max(b * b - c, 0).squareRoot()
        let dt = tMax / 16
        var od = V(repeating: 0)
        for i in 0..<16 {
            let q = o + sunDir * ((Float(i) + 0.5) * dt)
            let h = max(simd_length(q) - rEarth, 0)
            od += V(exp(-h / 8000), exp(-h / 1200), max(0, 1 - abs(h - 25000) / 15000)) * dt
        }
        let tau = betaR * od.x + betaM * (1.11 * od.y) + betaO3 * od.z
        let trans = V(exp(-tau.x), exp(-tau.y), exp(-tau.z))
        if preset == .midday {
            return trans * V(1.06, 1.01, 0.94) * 5.8
        }
        return trans * V(1.22, 0.94, 0.65) * 10.6
    }
}

// MARK: - Embedded Metal Shading Language (MSL) Hardware-RT Path Tracer

let metalSource = #"""
#include <metal_stdlib>
#include <metal_raytracing>
using namespace metal;
using namespace metal::raytracing;

struct GPUPrim {
    float4 loFlags;
    float4 hiFlags;
    float4 cyl;
    float4 tintJoints;
};

struct GPUNode {
    float loX, loY, loZ;
    int start;
    float hiX, hiY, hiZ;
    int countOrRight;
};

struct GPUParams {
    float4 eye;
    float4 forward;
    float4 right;
    float4 up;
    float4 sunDir;      // xyz = sunDir, w = sunAngularRadius
    float4 sunColor;    // xyz = sunColor, w = exposure
    float4 tile;        // x = scale, y = tileOrigin, z = tileSize, w = tanHalf
    uint size;
    uint sppTotal;
    uint sppStart;
    uint sppBatch;
    uint lutW;
    uint lutH;
    uint preset;        // 0 = golden-hour, 1 = midday, 2 = night, 3 = storm
    uint fullBleed;
};

// MARK: - RNG & Procedural Noise

struct Rng {
    uint s;
    inline float next() {
        s = s * 747796405u + 2891336453u;
        uint w = ((s >> ((s >> 28u) + 4u)) ^ s) * 277803737u;
        return float((w >> 22u) ^ w) * (1.0f / 4294967296.0f);
    }
};

inline float hash3(int x, int y, int z) {
    uint h = uint(x * 374761393 + y * 668265263 + z * 1440662683);
    h = (h ^ (h >> 13u)) * 1274126177u;
    h ^= h >> 16u;
    return float(h & 0xFFFFu) * (1.0f / 65535.0f);
}

inline float3 hash3v(int x, int y, int z) {
    return float3(hash3(x, y, z), hash3(x + 31, y + 17, z + 53), hash3(x + 71, y + 43, z + 19));
}

inline float valueNoise(float3 p) {
    float3 f = floor(p);
    float3 t = p - f;
    float3 u = t * t * (3.0f - 2.0f * t);
    int x = int(f.x), y = int(f.y), z = int(f.z);
    float c00 = mix(hash3(x, y, z), hash3(x + 1, y, z), u.x);
    float c10 = mix(hash3(x, y + 1, z), hash3(x + 1, y + 1, z), u.x);
    float c01 = mix(hash3(x, y, z + 1), hash3(x + 1, y, z + 1), u.x);
    float c11 = mix(hash3(x, y + 1, z + 1), hash3(x + 1, y + 1, z + 1), u.x);
    return mix(mix(c00, c10, u.y), mix(c01, c11, u.y), u.z);
}

inline float fbm(float3 p, int octaves) {
    float sum = 0.0f, amp = 0.5f;
    float3 q = p;
    for (int i = 0; i < octaves; ++i) {
        sum += amp * valueNoise(q);
        q = float3(q.x * 1.64f - q.z * 1.21f, q.y * 2.03f, q.x * 1.21f + q.z * 1.64f) + float3(13.7f, 7.1f, 19.3f);
        amp *= 0.5f;
    }
    return sum;
}

inline float ridgedFbm(float3 p, int octaves) {
    float sum = 0.0f, amp = 0.5f, weight = 1.0f;
    float3 q = p;
    for (int i = 0; i < octaves; ++i) {
        float n = 1.0f - fabs(2.0f * valueNoise(q) - 1.0f);
        n = n * n * weight;
        weight = clamp(n * 1.85f, 0.15f, 1.0f);
        sum += n * amp;
        q = float3(q.x * 1.68f - q.z * 1.18f, q.y * 2.05f, q.x * 1.18f + q.z * 1.68f) + float3(5.3f, 11.7f, 3.1f);
        amp *= 0.5f;
    }
    return sum;
}

inline float worleyBillow(float3 p) {
    float3 f = floor(p);
    int ix = int(f.x), iy = int(f.y), iz = int(f.z);
    float d2Min = 10.0f;
    for (int dz = -1; dz <= 1; ++dz) {
        for (int dy = -1; dy <= 1; ++dy) {
            for (int dx = -1; dx <= 1; ++dx) {
                float3 cell = float3(float(ix + dx), float(iy + dy), float(iz + dz))
                            + 0.12f + 0.76f * hash3v(ix + dx, iy + dy, iz + dz);
                float3 diff = p - cell;
                d2Min = min(d2Min, dot(diff, diff));
            }
        }
    }
    return clamp(1.0f - sqrt(d2Min) * 0.92f, 0.0f, 1.0f);
}

inline float noise1D(float x) {
    float f = floor(x);
    float t = x - f;
    float u = t * t * (3.0f - 2.0f * t);
    int i = int(f);
    return mix(hash3(i, 11, 29), hash3(i + 1, 11, 29), u);
}

inline float fbm1D(float x, int octaves) {
    float s = 0.0f, a = 0.5f, q = x;
    for (int i = 0; i < octaves; ++i) { s += a * noise1D(q); q = q * 2.07f + 13.1f; a *= 0.5f; }
    return s;
}

inline float ridged1D(float x, int octaves) {
    float s = 0.0f, a = 0.5f, q = x;
    for (int i = 0; i < octaves; ++i) {
        float n = 1.0f - fabs(2.0f * noise1D(q) - 1.0f);
        s += a * n * n;
        q = q * 2.13f + 17.3f;
        a *= 0.5f;
    }
    return s;
}

inline float segDist(float2 p, float2 a, float2 b) {
    float2 pa = p - a, ba = b - a;
    float h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6f), 0.0f, 1.0f);
    return length(pa - ba * h);
}

// MARK: - Physical Atmospheres (Golden Hour, Midday, Night, Storm)

constant float R_EARTH = 6360000.0f;
constant float R_ATM = 6420000.0f;
constant float3 BETA_R = float3(5.5e-6f, 13.8e-6f, 36.0e-6f);
constant float3 BETA_M = float3(16.0e-6f, 16.0e-6f, 16.0e-6f);
constant float3 BETA_O3 = float3(0.65e-6f, 1.88e-6f, 0.085e-6f) * 1.35f;

inline float2 raySphere(float3 o, float3 d, float r) {
    float b = dot(o, d);
    float c = dot(o, o) - r * r;
    float disc = b * b - c;
    if (disc < 0.0f) return float2(1.0f, -1.0f);
    float s = sqrt(disc);
    return float2(-b - s, -b + s);
}

inline float3 opticalDepth(float3 p, float3 d, float len, int steps) {
    float dt = len / float(steps);
    float3 od = float3(0.0f);
    for (int i = 0; i < steps; ++i) {
        float3 q = p + d * ((float(i) + 0.5f) * dt);
        float h = max(length(q) - R_EARTH, 0.0f);
        od += float3(exp(-h / 8000.0f), exp(-h / 1200.0f), max(0.0f, 1.0f - fabs(h - 25000.0f) / 15000.0f)) * dt;
    }
    return od;
}

inline float3 sunTransmittance(float3 sunDir) {
    float3 o = float3(0.0f, R_EARTH + 300.0f, 0.0f);
    float tMax = raySphere(o, sunDir, R_ATM).y;
    float3 od = opticalDepth(o, sunDir, tMax, 16);
    float3 tau = BETA_R * od.x + BETA_M * (1.11f * od.y) + BETA_O3 * od.z;
    return exp(-tau);
}

/// Crisp multi-scale 3D starfield + faint diagonal Milky Way band for the Night sky.
inline float3 evalStarfield(float3 dir, float3 camRight, float3 camFwd) {
    if (dir.y < 0.01f) return float3(0.0f);
    float horizVis = smoothstep(0.01f, 0.14f, dir.y);
    float3 stars = float3(0.0f);

    // Two layers of crisp pinpoint stars + faint star dust
    for (int layer = 0; layer < 2; ++layer) {
        float scale = (layer == 0) ? 105.0f : 235.0f;
        float3 p = dir * scale;
        float3 cell = floor(p);
        int ix = int(cell.x), iy = int(cell.y), iz = int(cell.z);
        float3 rnd = hash3v(ix + layer * 131, iy + layer * 257, iz + layer * 401);
        float chance = (layer == 0) ? 0.89f : 0.84f;
        if (rnd.x > chance) {
            float3 starPos = cell + 0.22f + 0.56f * hash3v(ix + 19, iy + 73, iz + 149);
            float d = length(p - starPos);
            float radius = (layer == 0) ? 0.15f : 0.13f;
            float b = pow(clamp(1.0f - d / radius, 0.0f, 1.0f), 3.6f);
            float mag = pow((rnd.x - chance) / (1.0f - chance), 1.45f);
            float3 tint = mix(float3(0.74f, 0.86f, 1.18f), float3(1.16f, 0.96f, 0.74f), rnd.y);
            stars += tint * b * mag * ((layer == 0) ? 5.8f : 1.9f);
        }
    }

    // Subtle diagonal Milky Way band sweeping across the upper sky behind the Mausoleum
    float3 hFwd = normalize(float3(camFwd.x, 0.0f, camFwd.z));
    float3 hRight = normalize(float3(camRight.x, 0.0f, camRight.z));
    float sx = dot(dir, hRight);
    float sy = dir.y;
    float bandCoord = (sy - 0.16f) + sx * 0.42f;
    float mwEnv = exp(-bandCoord * bandCoord * 46.0f) * smoothstep(0.04f, 0.18f, sy);
    float mwCloud = fbm(dir * 10.5f + float3(2.1f, 4.7f, 1.3f), 5);
    float mwDust = smoothstep(0.36f, 0.64f, fbm(dir * 17.0f - float3(3.4f, 1.2f, 6.8f), 4));
    float3 mwCol = mix(float3(0.035f, 0.055f, 0.115f), float3(0.11f, 0.145f, 0.26f), mwCloud)
                 * mwEnv * (1.0f - 0.62f * mwDust) * 0.65f;

    return (stars + mwCol) * horizVis;
}

inline float3 evalAtmosphere(float3 dir, float3 sunDir, float3 camRight, float3 camFwd, uint preset, bool includeSunDisk, bool highDetail) {
    if (preset == 2u) {
        // Deep velvety starlit midnight Mediterranean sky (high contrast against moonlit marble & warm amber glow!)
        float y = clamp(dir.y, 0.0f, 1.0f);
        float3 zenith = float3(0.0025f, 0.0055f, 0.020f);
        float3 midSky = float3(0.008f, 0.017f, 0.046f);
        float3 horizon = float3(0.022f, 0.038f, 0.078f);
        float3 col = mix(horizon, midSky, smoothstep(0.0f, 0.18f, y));
        col = mix(col, zenith, smoothstep(0.12f, 0.48f, y));
        float mu = max(dot(dir, sunDir), 0.0f);
        col += float3(0.035f, 0.058f, 0.115f) * pow(mu, 4.5f) * 0.65f;
        if (highDetail) {
            col += evalStarfield(dir, camRight, camFwd);
        }
        return col;
    }

    if (preset == 3u) {
        // Deep menacing charcoal-slate Aegean storm sky
        float y = clamp(dir.y, 0.0f, 1.0f);
        float3 zenith = float3(0.006f, 0.009f, 0.020f);
        float3 midSky = float3(0.016f, 0.025f, 0.046f);
        float3 horizon = float3(0.045f, 0.064f, 0.102f);
        float3 col = mix(horizon, midSky, smoothstep(0.0f, 0.16f, y));
        col = mix(col, zenith, smoothstep(0.14f, 0.48f, y));
        return col;
    }

    float3 dNorm = normalize(float3(dir.x, max(dir.y, 0.002f), dir.z));
    float3 o = float3(0.0f, R_EARTH + 300.0f, 0.0f);
    float tMax = raySphere(o, dNorm, R_ATM).y;
    const int steps = 16;
    float dt = tMax / float(steps);

    float3 sumR = float3(0.0f), sumM = float3(0.0f), odView = float3(0.0f);
    float mu = dot(dNorm, sunDir);
    float phaseR = 3.0f / (16.0f * M_PI_F) * (1.0f + mu * mu);
    float g = (preset == 1u) ? 0.74f : 0.80f;
    float phaseM = 3.0f / (8.0f * M_PI_F) * ((1.0f - g * g) * (1.0f + mu * mu))
                 / ((2.0f + g * g) * pow(1.0f + g * g - 2.0f * g * mu, 1.5f));

    for (int i = 0; i < steps; ++i) {
        float3 q = o + dNorm * ((float(i) + 0.5f) * dt);
        float h = max(length(q) - R_EARTH, 0.0f);
        float hr = exp(-h / 8000.0f) * dt;
        float hm = exp(-h / 1200.0f) * dt;
        float ho = max(0.0f, 1.0f - fabs(h - 25000.0f) / 15000.0f) * dt;
        odView += float3(hr, hm, ho);

        float tSun = raySphere(q, sunDir, R_ATM).y;
        float3 odSun = opticalDepth(q, sunDir, tSun, 6);
        float3 total = odView + odSun;
        float3 tau = BETA_R * total.x + BETA_M * (1.11f * total.y) + BETA_O3 * total.z;
        float3 atten = exp(-tau);
        sumR += atten * hr;
        sumM += atten * hm;
    }

    if (preset == 1u) {
        float3 col = (sumR * BETA_R * phaseR + sumM * BETA_M * 0.42f * phaseM) * 15.0f;
        float y = clamp(dir.y, 0.0f, 1.0f);
        float3 deepCobalt = float3(0.028f, 0.175f, 0.74f);
        float3 midCerulean = float3(0.11f, 0.40f, 0.92f);
        float3 horizonAzure = float3(0.48f, 0.77f, 1.04f);
        float3 targetSky = mix(horizonAzure, midCerulean, smoothstep(0.0f, 0.24f, y));
        targetSky = mix(targetSky, deepCobalt, smoothstep(0.18f, 0.56f, y));
        col = mix(col, targetSky, 0.68f);
        if (includeSunDisk) {
            float cosSun = dot(dir, sunDir);
            if (cosSun > cos(1.2f * M_PI_F / 180.0f)) {
                float disk = smoothstep(cos(1.2f * M_PI_F / 180.0f), cos(0.42f * M_PI_F / 180.0f), cosSun);
                col += sunTransmittance(sunDir) * disk * 40.0f;
            }
        }
        return col;
    }

    // Golden-hour atmosphere
    float3 col = (sumR * BETA_R * phaseR + sumM * BETA_M * phaseM) * 24.0f;
    float highSky = smoothstep(0.05f, 0.34f, dir.y);
    float3 zenithBlue = float3(0.025f, 0.115f, 0.44f) * (0.55f + 0.30f * (1.0f - clamp(dir.y, 0.0f, 1.0f)));
    col = mix(col, col * float3(0.36f, 0.66f, 1.16f) + zenithBlue * 0.42f, highSky * 0.90f);

    float horizon = pow(1.0f - clamp(dir.y, 0.0f, 1.0f), 6.2f);
    float sunSide = pow(clamp(0.5f + 0.5f * mu, 0.0f, 1.0f), 2.1f);
    col *= mix(float3(1.08f, 0.87f, 0.84f), float3(1.0f), smoothstep(0.0f, 0.18f, dir.y));
    col += float3(1.88f, 0.56f, 0.11f) * horizon * (0.14f + 1.48f * sunSide) * 0.76f;
    float midGlow = pow(1.0f - clamp(dir.y, 0.0f, 1.0f), 2.7f) * pow(clamp(0.5f + 0.5f * mu, 0.0f, 1.0f), 2.6f);
    col += float3(1.02f, 0.40f, 0.11f) * midGlow * 0.34f;

    if (includeSunDisk) {
        float cosSun = dot(dir, sunDir);
        if (cosSun > cos(1.4f * M_PI_F / 180.0f)) {
            float disk = smoothstep(cos(1.4f * M_PI_F / 180.0f), cos(0.45f * M_PI_F / 180.0f), cosSun);
            col += sunTransmittance(sunDir) * disk * 55.0f;
        }
    }
    return col;
}

// MARK: - 3D Volumetric Cumulus & Storm Thunderhead Clouds

inline float sminPoly(float a, float b, float k) {
    float h = max(k - fabs(a - b), 0.0f) / k;
    return min(a, b) - h * h * k * 0.25f;
}

inline float cumulusField3D(float3 p, bool highDetail) {
    if (p.y < -0.15f || p.y > 3.10f) return -1.0f;

    const int NUM_DOMES = 18;
    const float4 domes[NUM_DOMES] = {
        float4(-2.22f, 0.46f, 8.6f, 1.08f),
        float4(-1.54f, 0.56f, 8.9f, 0.88f),
        float4(-2.68f, 1.08f, 8.5f, 1.02f),
        float4(-2.02f, 1.54f, 8.7f, 0.88f),
        float4(-3.16f, 0.66f, 9.1f, 1.08f),
        float4(-2.46f, 1.94f, 8.9f, 0.72f),
        float4(-1.42f, 1.24f, 9.1f, 0.74f),
        float4(2.42f, 0.44f, 8.6f, 1.06f),
        float4(1.78f, 0.54f, 8.9f, 0.86f),
        float4(2.74f, 1.04f, 8.4f, 1.00f),
        float4(2.22f, 1.54f, 8.5f, 0.86f),
        float4(2.92f, 1.66f, 8.7f, 0.80f),
        float4(3.32f, 0.66f, 9.0f, 1.08f),
        float4(2.54f, 2.08f, 8.8f, 0.68f),
        float4(-1.58f, 2.24f, 10.5f, 0.50f),
        float4(1.62f, 2.26f, 10.6f, 0.48f),
        float4(0.55f, 0.30f, 10.8f, 0.76f),
        float4(-0.62f, 0.30f, 10.8f, 0.76f)
    };

    float dMin = 10.0f;
    for (int i = 0; i < NUM_DOMES; ++i) {
        float3 c = domes[i].xyz;
        float rad = domes[i].w;
        float3 q = (p - c);
        if (q.y < 0.0f) q.y *= 1.50f;
        float d = length(q) - rad;
        dMin = sminPoly(dMin, d, 0.30f);
    }

    float baseField = -dMin;
    if (baseField < -0.45f) return -1.0f;

    float w1 = worleyBillow(p * 1.38f + float3(1.7f, 0.4f, 2.9f));
    float w2 = worleyBillow(p * 2.85f + float3(5.3f, 2.1f, 7.8f));
    float billow = w1 * 0.70f + w2 * 0.30f;
    float field = baseField + (billow - 0.46f) * 0.56f;

    if (highDetail && field > -0.14f) {
        float w3 = worleyBillow(p * 6.0f + float3(9.1f, 3.7f, 1.4f));
        float w4 = worleyBillow(p * 12.0f - float3(2.3f, 6.1f, 4.7f));
        field += (w3 - 0.48f) * 0.14f + (w4 - 0.50f) * 0.05f;
    }

    float baseWave = (fbm(float3(p.x * 0.65f + 2.1f, 0.5f, p.z * 0.45f + 4.7f), 3) - 0.5f) * 0.34f;
    float floorClip = smoothstep(-0.04f + baseWave, 0.32f + baseWave, p.y);
    return field * floorClip - (1.0f - floorClip) * 0.30f;
}

inline float cumulusDensity3D(float3 p, bool highDetail) {
    return clamp(smoothstep(0.01f, 0.14f, cumulusField3D(p, highDetail)), 0.0f, 1.0f);
}

inline float3 raymarchCumulus(float3 dir, float3 sunDir, float3 skyBg, float3 camRight, float3 camFwd, bool highDetail) {
    if (dir.y < -0.02f) return skyBg;

    float3 horizFwd = normalize(float3(camFwd.x, 0.0f, camFwd.z));
    float3 horizRight = normalize(float3(camRight.x, 0.0f, camRight.z));
    float3 rDir = float3(dot(dir, horizRight), dir.y, dot(dir, horizFwd));
    float3 sDir = normalize(float3(dot(sunDir, horizRight), sunDir.y, dot(sunDir, horizFwd)));

    if (rDir.z < 0.25f) return skyBg;
    float tMin = max(6.2f / rDir.z, 0.0f);
    float tMax = min(13.2f / rDir.z, 22.0f);
    if (tMax <= tMin) return skyBg;

    int steps = highDetail ? 68 : 26;
    float dt = (tMax - tMin) / float(steps);
    float jitter = fract(sin(dot(dir.xy, float2(12.9898f, 78.233f))) * 43758.5453f);

    float mu = dot(dir, sunDir);
    float hgFwd = 0.25f / pow(max(1.0f + 0.58f * 0.58f - 1.16f * mu, 0.05f), 1.5f);
    float hgBack = 0.25f / pow(max(1.0f + 0.25f * 0.25f + 0.50f * mu, 0.10f), 1.5f);
    float phase = mix(hgBack, hgFwd, 0.65f);

    float3 accumLight = float3(0.0f);
    float trans = 1.0f;

    for (int i = 0; i < steps; ++i) {
        float t = tMin + (float(i) + jitter) * dt;
        float3 pos = rDir * t;
        pos.y -= 0.06f;
        float f = cumulusField3D(pos, highDetail);
        if (f > 0.005f) {
            float dens = clamp(smoothstep(0.01f, 0.14f, f), 0.0f, 1.0f);
            float sunOpt = 0.0f;
            float sStep = 0.18f;
            for (int k = 1; k <= 6; ++k) {
                float dist = float(k) * sStep * (1.0f + 0.18f * float(k));
                sunOpt += cumulusDensity3D(pos + sDir * dist, false) * sStep;
            }
            float fSun = cumulusField3D(pos + sDir * 0.10f, false);
            float bubbleLit = clamp((f - fSun) * 3.4f + 0.55f, 0.15f, 1.25f);

            float beerDirect = exp(-sunOpt * 5.8f);
            float beerMulti = exp(-sunOpt * 1.45f) * 0.30f;
            float direct = max(beerDirect, beerMulti) * bubbleLit;
            float heightGrad = smoothstep(0.10f, 1.50f, pos.y);

            float3 sunCol = float3(1.88f, 1.84f, 1.76f) * direct * (0.64f + 0.36f * phase);
            float3 shadowCol = mix(float3(0.17f, 0.29f, 0.52f), float3(0.46f, 0.65f, 0.90f), heightGrad) * 0.68f;
            float3 bounceCol = float3(0.18f, 0.24f, 0.34f) * (1.0f - heightGrad) * 0.32f;
            float3 sampleCol = sunCol + shadowCol + bounceCol;

            float haze = smoothstep(0.12f, -0.01f, dir.y) * 0.32f;
            sampleCol = mix(sampleCol, skyBg, haze);

            float sigma = dens * 7.8f;
            float stepTrans = exp(-sigma * dt);
            accumLight += trans * sampleCol * (1.0f - stepTrans);
            trans *= stepTrans;
            if (trans < 0.012f) break;
        }
    }

    return accumLight + trans * skyBg;
}

/// Dramatic brooding 3D storm thunderheads illuminated internally by the lightning strike!
inline float stormCloudField3D(float3 p, bool highDetail) {
    if (p.y < 0.25f || p.y > 3.60f) return -1.0f;

    // Towering brooding cumulonimbus anvil ceiling spanning across the upper sky
    const int NUM_STORM = 16;
    const float4 domes[NUM_STORM] = {
        float4(-2.60f, 1.85f, 8.6f, 1.35f),
        float4(-1.45f, 2.20f, 8.8f, 1.28f),
        float4(-0.15f, 2.45f, 9.0f, 1.25f),
        float4(1.25f, 2.25f, 8.8f, 1.32f),
        float4(2.55f, 1.95f, 8.5f, 1.38f),
        float4(-3.10f, 1.15f, 9.2f, 1.22f),
        float4(3.05f, 1.15f, 9.0f, 1.25f),
        float4(-1.90f, 2.78f, 8.4f, 1.15f),
        float4(0.45f, 2.95f, 8.5f, 1.20f),
        float4(1.95f, 2.75f, 8.4f, 1.18f),
        float4(-0.85f, 1.55f, 9.8f, 0.92f),
        float4(1.10f, 1.45f, 9.6f, 0.96f),
        float4(-2.20f, 1.35f, 9.4f, 0.98f),
        float4(2.15f, 1.30f, 9.4f, 1.02f),
        float4(-3.35f, 2.45f, 9.0f, 1.25f),
        float4(3.35f, 2.40f, 9.0f, 1.25f)
    };

    float dMin = 10.0f;
    for (int i = 0; i < NUM_STORM; ++i) {
        float3 q = p - domes[i].xyz;
        if (q.y < 0.0f) q.y *= 1.55f;
        dMin = sminPoly(dMin, length(q) - domes[i].w, 0.42f);
    }

    float baseField = -dMin;
    if (baseField < -0.50f) return -1.0f;

    float w1 = worleyBillow(p * 1.15f + float3(3.1f, 0.8f, 5.2f));
    float w2 = worleyBillow(p * 2.45f + float3(8.4f, 2.9f, 1.7f));
    float field = baseField + (w1 * 0.65f + w2 * 0.35f - 0.46f) * 0.66f;
    if (highDetail && field > -0.18f) {
        float w3 = worleyBillow(p * 5.2f + float3(1.9f, 6.2f, 4.3f));
        field += (w3 - 0.48f) * 0.18f;
    }

    float baseWave = (fbm(float3(p.x * 0.55f + 4.1f, 0.4f, p.z * 0.40f + 2.3f), 3) - 0.5f) * 0.45f;
    float floorClip = smoothstep(0.45f + baseWave, 1.05f + baseWave, p.y);
    return field * floorClip - (1.0f - floorClip) * 0.35f;
}

/// Razor-sharp photographic forked lightning bolt with organic fractal kinks & delicate tapering branches.
inline float3 evalLightningBolt(float3 dir, float3 camRight, float3 camFwd) {
    float3 hFwd = normalize(float3(camFwd.x, 0.0f, camFwd.z));
    float3 hRight = normalize(float3(camRight.x, 0.0f, camRight.z));
    float z = dot(dir, hFwd);
    if (z < 0.3f) return float3(0.0f);
    float2 uv = float2(dot(dir, hRight) / z, dir.y / z);

    // Main jagged lightning channel erupting from the upper-left storm cloud down to the horizon ridge
    const int N_MAIN = 15;
    const float2 mainPts[N_MAIN] = {
        float2(-0.220f, 0.345f),
        float2(-0.205f, 0.314f),
        float2(-0.228f, 0.286f),
        float2(-0.198f, 0.256f),
        float2(-0.214f, 0.230f),
        float2(-0.192f, 0.202f),
        float2(-0.210f, 0.174f),
        float2(-0.188f, 0.146f),
        float2(-0.204f, 0.118f),
        float2(-0.186f, 0.090f),
        float2(-0.198f, 0.062f),
        float2(-0.180f, 0.034f),
        float2(-0.192f, 0.008f),
        float2(-0.178f, -0.018f),
        float2(-0.184f, -0.042f)
    };

    // Upper-left jagged branch
    const int N_B1 = 7;
    const float2 b1Pts[N_B1] = {
        float2(-0.228f, 0.286f),
        float2(-0.248f, 0.262f),
        float2(-0.242f, 0.238f),
        float2(-0.266f, 0.212f),
        float2(-0.258f, 0.188f),
        float2(-0.278f, 0.164f),
        float2(-0.288f, 0.144f)
    };

    // Secondary twig off branch 1
    const int N_B1B = 4;
    const float2 b1bPts[N_B1B] = {
        float2(-0.242f, 0.238f),
        float2(-0.226f, 0.218f),
        float2(-0.234f, 0.198f),
        float2(-0.224f, 0.182f)
    };

    // Delicate right-reaching branch arcing toward the temple crown (stops well clear of the roof!)
    const int N_B2 = 5;
    const float2 b2Pts[N_B2] = {
        float2(-0.198f, 0.256f),
        float2(-0.176f, 0.236f),
        float2(-0.182f, 0.218f),
        float2(-0.164f, 0.200f),
        float2(-0.158f, 0.184f)
    };

    // Lower-left fork
    const int N_B3 = 5;
    const float2 b3Pts[N_B3] = {
        float2(-0.210f, 0.174f),
        float2(-0.230f, 0.150f),
        float2(-0.224f, 0.128f),
        float2(-0.244f, 0.106f),
        float2(-0.254f, 0.088f)
    };

    // Fine multi-scale fractal crackle so every segment looks organically jagged like real high-voltage plasma!
    float2 crackle = float2(
        (fbm1D(uv.y * 120.0f + 3.1f, 4) - 0.5f) * 0.0052f + (noise1D(uv.y * 420.0f + 1.7f) - 0.5f) * 0.0014f,
        (fbm1D(uv.x * 120.0f + 7.4f, 4) - 0.5f) * 0.0022f
    );
    float2 q = uv + crackle;

    float dMain = 10.0f;
    for (int i = 0; i < N_MAIN - 1; ++i) {
        dMain = min(dMain, segDist(q, mainPts[i], mainPts[i + 1]));
    }
    float dBranch = 10.0f;
    for (int i = 0; i < N_B1 - 1; ++i) dBranch = min(dBranch, segDist(q, b1Pts[i], b1Pts[i + 1]));
    for (int i = 0; i < N_B1B - 1; ++i) dBranch = min(dBranch, segDist(q, b1bPts[i], b1bPts[i + 1]));
    for (int i = 0; i < N_B2 - 1; ++i) dBranch = min(dBranch, segDist(q, b2Pts[i], b2Pts[i + 1]));
    for (int i = 0; i < N_B3 - 1; ++i) dBranch = min(dBranch, segDist(q, b3Pts[i], b3Pts[i + 1]));

    // Erupt out of the storm cloud deck at the top
    float topFade = smoothstep(0.352f, 0.250f, uv.y);

    // Razor-sharp photographic core + tight electric violet-blue corona + subtle wide atmospheric glow
    float coreMain = exp(-dMain * 1900.0f) * 24.0f + exp(-dMain * 420.0f) * 2.2f;
    float haloMain = exp(-dMain * 52.0f) * 0.34f + exp(-dMain * 11.0f) * 0.11f;
    float coreBr = exp(-dBranch * 2800.0f) * 10.5f + exp(-dBranch * 620.0f) * 0.95f;
    float haloBr = exp(-dBranch * 85.0f) * 0.14f;

    float3 whiteHot = float3(1.10f, 1.12f, 1.30f);
    float3 plasma = float3(0.45f, 0.68f, 1.55f);
    return (whiteHot * (coreMain + coreBr) + plasma * (haloMain + haloBr)) * topFade;
}

inline float3 raymarchStormClouds(float3 dir, float3 skyBg, float3 camRight, float3 camFwd, bool highDetail) {
    if (dir.y < 0.01f) return skyBg;

    float3 horizFwd = normalize(float3(camFwd.x, 0.0f, camFwd.z));
    float3 horizRight = normalize(float3(camRight.x, 0.0f, camRight.z));
    float3 rDir = float3(dot(dir, horizRight), dir.y, dot(dir, horizFwd));
    if (rDir.z < 0.20f) return skyBg;

    float tMin = max(5.6f / rDir.z, 0.0f);
    float tMax = min(13.5f / rDir.z, 24.0f);
    if (tMax <= tMin) return skyBg;

    int steps = highDetail ? 56 : 22;
    float dt = (tMax - tMin) / float(steps);
    float jitter = fract(sin(dot(dir.xy, float2(12.9898f, 78.233f))) * 43758.5453f);

    // Tighter localized lightning origin inside the left thunderhead so the rest of the sky stays menacingly dark!
    const float3 boltOrigin = float3(-1.90f, 2.35f, 8.9f);
    const float3 boltMid = float3(-1.72f, 1.25f, 8.9f);

    float3 accumLight = float3(0.0f);
    float trans = 1.0f;

    for (int i = 0; i < steps; ++i) {
        float t = tMin + (float(i) + jitter) * dt;
        float3 pos = rDir * t;
        float f = stormCloudField3D(pos, highDetail);
        if (f > 0.005f) {
            float dens = clamp(smoothstep(0.01f, 0.18f, f), 0.0f, 1.0f);

            float dBolt1 = length(pos - boltOrigin);
            float dBolt2 = length(pos - boltMid);
            float flash1 = 1.0f / (0.28f + dBolt1 * dBolt1 * 1.45f);
            float flash2 = 1.0f / (0.45f + dBolt2 * dBolt2 * 1.20f);
            float3 toBolt = normalize(boltOrigin - pos);
            float fBolt = stormCloudField3D(pos + toBolt * 0.20f, false);
            float edgeGlow = clamp((f - fBolt) * 2.6f + 0.45f, 0.10f, 1.45f);

            float3 boltLit = float3(0.48f, 0.68f, 1.45f) * (flash1 * 1.05f + flash2 * 0.55f) * edgeGlow;
            float heightGrad = smoothstep(0.6f, 2.9f, pos.y);
            float3 darkStorm = mix(float3(0.009f, 0.013f, 0.026f), float3(0.032f, 0.044f, 0.076f), heightGrad);
            float3 sampleCol = darkStorm + boltLit;

            float sigma = dens * 5.2f;
            float stepTrans = exp(-sigma * dt);
            accumLight += trans * sampleCol * (1.0f - stepTrans);
            trans *= stepTrans;
            if (trans < 0.015f) break;
        }
    }

    return accumLight + trans * skyBg;
}

// MARK: - Unified Sky & Cloud Evaluator

inline float cloudDensityGolden(float3 p, bool highDetail) {
    float3 q = float3(p.x * 0.55f + p.z * 0.36f, p.y, p.z * 0.90f - p.x * 0.36f);
    float warp = fbm(q * 0.28f + float3(3.2f, 0.0f, 1.7f), 3);
    float n1 = fbm(q * 0.50f + float3(warp * 1.2f + 1.8f, 0.0f, -warp * 0.9f + 5.9f), highDetail ? 6 : 3);
    float n2 = fbm(q * 1.40f + float3(n1 * 1.4f, 0.2f, -n1 * 1.1f), highDetail ? 5 : 2);
    return smoothstep(0.495f, 0.73f, n1 * 0.62f + n2 * 0.38f);
}

inline float farRidgeHeight(float a) {
    return -0.024f + 0.044f * fbm1D(a * 2.6f + 4.5f, 6) + 0.024f * ridged1D(a * 3.4f + 2.1f, 5);
}

inline float midRidgeHeight(float a) {
    return -0.054f + 0.038f * fbm1D(a * 3.8f + 10.7f, 6) + 0.022f * ridged1D(a * 4.9f + 6.3f, 5);
}

inline float3 evalSkyAndClouds(float3 dir, float3 sunDir, float3 camRight, float3 camFwd, uint preset, bool highDetail, bool includeSunDisk) {
    float3 sky = evalAtmosphere(dir, sunDir, camRight, camFwd, preset, includeSunDisk, highDetail);

    if (preset == 1u) {
        sky = raymarchCumulus(dir, sunDir, sky, camRight, camFwd, highDetail);
        if (dir.y < 0.095f) {
            float az = atan2(dir.z, dir.x);
            float3 hazeCol = float3(0.42f, 0.68f, 0.96f);
            float farH = farRidgeHeight(az);
            if (dir.y < farH) {
                float depthBelow = clamp((farH - dir.y) / 0.055f, 0.0f, 1.0f);
                float3 mCol = mix(float3(0.16f, 0.32f, 0.56f), hazeCol, 0.44f + 0.36f * depthBelow);
                sky = mix(sky, mCol, smoothstep(farH, farH - 0.0020f, dir.y));
            }
            float midH = midRidgeHeight(az);
            if (dir.y < midH) {
                float depthBelow = clamp((midH - dir.y) / 0.050f, 0.0f, 1.0f);
                float mottle = fbm(float3(az * 7.5f + dir.y * 18.0f, dir.y * 36.0f, 2.3f), 3);
                float3 mCol = mix(float3(0.11f, 0.24f, 0.42f) * (0.86f + 0.26f * mottle), hazeCol, 0.24f + 0.34f * depthBelow);
                sky = mix(sky, mCol, smoothstep(midH, midH - 0.0018f, dir.y));
            }
            if (dir.y < -0.028f) {
                sky = mix(sky, float3(0.06f, 0.26f, 0.54f), smoothstep(-0.028f, -0.045f, dir.y) * 0.65f);
            }
        }
        return sky;
    }

    if (preset == 2u) {
        // Ultra-delicate translucent nocturnal silver cloud wisps (never hides the crisp stars!)
        if (dir.y > 0.05f) {
            float3 o = float3(0.0f, R_EARTH + 300.0f, 0.0f);
            float tCloud = raySphere(o, dir, R_EARTH + 4600.0f).y;
            if (tCloud > 0.0f && tCloud < 85000.0f) {
                float3 hit = o + dir * tCloud;
                float3 cp = float3(hit.x, 0.0f, hit.z) * 0.00024f;
                float dens = smoothstep(0.58f, 0.82f, fbm(cp * 0.52f + float3(4.2f, 0.0f, 2.7f), highDetail ? 5 : 3));
                if (dens > 0.002f) {
                    float mu = max(dot(dir, sunDir), 0.0f);
                    float3 cCol = mix(float3(0.012f, 0.022f, 0.048f), float3(0.085f, 0.135f, 0.25f), pow(mu, 1.8f));
                    float alpha = clamp(dens * 0.30f * smoothstep(0.05f, 0.16f, dir.y) * smoothstep(0.50f, 0.22f, dir.y), 0.0f, 0.34f);
                    sky = mix(sky, cCol, alpha);
                }
            }
        }
        // Midnight Aegean coastal ridges & dark moonlit sea
        if (dir.y < 0.095f) {
            float az = atan2(dir.z, dir.x);
            float3 hazeCol = float3(0.020f, 0.035f, 0.072f);
            float farH = farRidgeHeight(az);
            if (dir.y < farH) {
                float depthBelow = clamp((farH - dir.y) / 0.055f, 0.0f, 1.0f);
                sky = mix(sky, mix(float3(0.007f, 0.014f, 0.036f), hazeCol, 0.35f + 0.45f * depthBelow), smoothstep(farH, farH - 0.0020f, dir.y));
            }
            float midH = midRidgeHeight(az);
            if (dir.y < midH) {
                float depthBelow = clamp((midH - dir.y) / 0.050f, 0.0f, 1.0f);
                sky = mix(sky, mix(float3(0.004f, 0.008f, 0.022f), hazeCol, 0.18f + 0.35f * depthBelow), smoothstep(midH, midH - 0.0018f, dir.y));
            }
        }
        return sky;
    }

    if (preset == 3u) {
        // Brooding 3D thunderheads + jagged forked lightning bolt + electrified horizon ridges!
        sky = raymarchStormClouds(dir, sky, camRight, camFwd, highDetail);
        if (highDetail) {
            sky += evalLightningBolt(dir, camRight, camFwd);
        }
        if (dir.y < 0.095f) {
            float az = atan2(dir.z, dir.x);
            float3 dH = normalize(float3(dir.x, 0.0f, dir.z));
            float3 sH = normalize(float3(sunDir.x, 0.0f, sunDir.z));
            float mu = clamp(0.5f + 0.5f * dot(dH, sH), 0.0f, 1.0f);
            float3 hazeCol = mix(float3(0.045f, 0.065f, 0.11f), float3(0.24f, 0.36f, 0.62f), pow(mu, 2.2f));
            float farH = farRidgeHeight(az);
            if (dir.y < farH) {
                float depthBelow = clamp((farH - dir.y) / 0.055f, 0.0f, 1.0f);
                sky = mix(sky, mix(float3(0.018f, 0.028f, 0.052f), hazeCol, 0.38f + 0.42f * depthBelow), smoothstep(farH, farH - 0.0020f, dir.y));
            }
            float midH = midRidgeHeight(az);
            if (dir.y < midH) {
                float depthBelow = clamp((midH - dir.y) / 0.050f, 0.0f, 1.0f);
                sky = mix(sky, mix(float3(0.010f, 0.016f, 0.034f), hazeCol, 0.20f + 0.32f * depthBelow), smoothstep(midH, midH - 0.0018f, dir.y));
            }
        }
        return sky;
    }

    // Golden-hour preset
    if (dir.y > 0.025f) {
        float3 o = float3(0.0f, R_EARTH + 300.0f, 0.0f);
        float tCloud = raySphere(o, dir, R_EARTH + 3400.0f).y;
        if (tCloud > 0.0f && tCloud < 90000.0f) {
            float3 hit = o + dir * tCloud;
            float3 cp = float3(hit.x, 0.0f, hit.z) * 0.00024f;
            float dens = cloudDensityGolden(cp, highDetail);
            if (dens > 0.002f) {
                float3 stepSun = float3(sunDir.x, 0.0f, sunDir.z) * 0.30f;
                float d1 = cloudDensityGolden(cp + stepSun * 0.6f, false);
                float d2 = cloudDensityGolden(cp + stepSun * 1.6f, false);
                float d3 = cloudDensityGolden(cp + stepSun * 3.0f, false);
                float beer = exp(-(d1 * 0.55f + d2 * 0.80f + d3 * 1.0f) * 2.7f);
                float rim = exp(-dens * 2.2f);

                float mu = dot(dir, sunDir);
                float hgFwd = 0.26f / pow(max(1.0f + 0.64f * 0.64f - 1.28f * mu, 0.04f), 1.5f);
                float hgBack = 0.26f / pow(max(1.0f + 0.30f * 0.30f + 0.60f * mu, 0.1f), 1.5f);
                float phase = mix(hgBack, hgFwd, 0.78f);

                float3 sunGlow = float3(2.05f, 0.86f, 0.28f) * (beer * (0.42f + 0.92f * phase) + 0.38f * rim * max(0.30f + mu, 0.0f)) * 1.65f;
                float3 coolBelly = mix(float3(0.06f, 0.12f, 0.28f), float3(0.19f, 0.18f, 0.31f), smoothstep(0.30f, 0.05f, dir.y)) * 0.60f;
                float3 cloudCol = sunGlow + coolBelly;

                float horizFade = smoothstep(0.025f, 0.12f, dir.y) * smoothstep(0.65f, 0.26f, dir.y);
                float alpha = clamp(dens * 0.85f * horizFade, 0.0f, 0.90f);
                float distFade = exp(-tCloud / 65000.0f);
                sky = mix(sky, mix(sky, cloudCol, distFade), alpha);
            }
        }
    }

    if (dir.y < 0.095f) {
        float az = atan2(dir.z, dir.x);
        float3 dH = normalize(float3(dir.x, 0.0f, dir.z));
        float3 sH = normalize(float3(sunDir.x, 0.0f, sunDir.z));
        float mu = clamp(0.5f + 0.5f * dot(dH, sH), 0.0f, 1.0f);
        float3 hazeCol = mix(float3(0.16f, 0.22f, 0.40f), float3(1.35f, 0.58f, 0.18f), pow(mu, 2.0f)) * 0.58f;

        float farH = farRidgeHeight(az);
        if (dir.y < farH) {
            float depthBelow = clamp((farH - dir.y) / 0.055f, 0.0f, 1.0f);
            float crestRim = smoothstep(0.012f, 0.0f, farH - dir.y) * pow(mu, 1.5f);
            float3 baseCol = mix(float3(0.11f, 0.15f, 0.29f), float3(0.44f, 0.26f, 0.18f), pow(mu, 1.7f)) * 0.58f;
            float3 mCol = mix(baseCol, hazeCol, 0.44f + 0.40f * depthBelow) + float3(0.32f, 0.16f, 0.06f) * crestRim * 0.45f;
            sky = mix(sky, mCol, smoothstep(farH, farH - 0.0020f, dir.y));
        }

        float midH = midRidgeHeight(az);
        if (dir.y < midH) {
            float depthBelow = clamp((midH - dir.y) / 0.050f, 0.0f, 1.0f);
            float mottle = fbm(float3(az * 7.5f + dir.y * 18.0f, dir.y * 36.0f, 2.3f), 3);
            float3 baseCol = mix(float3(0.07f, 0.11f, 0.22f), float3(0.34f, 0.20f, 0.14f), pow(mu, 1.9f)) * (0.48f + 0.14f * mottle);
            float3 mCol = mix(baseCol, hazeCol, 0.24f + 0.36f * depthBelow);
            sky = mix(sky, mCol, smoothstep(midH, midH - 0.0018f, dir.y));
        }
    }

    return sky;
}

kernel void buildSkyLUT(
    constant GPUParams& params [[buffer(0)]],
    device float4* skyLUT [[buffer(1)]],
    uint2 gid [[thread_position_in_grid]]
) {
    if (gid.x >= params.lutW || gid.y >= params.lutH) return;
    float theta = (float(gid.y) + 0.5f) / float(params.lutH) * M_PI_F;
    float phi = (float(gid.x) + 0.5f) / float(params.lutW) * 2.0f * M_PI_F - M_PI_F;
    float sinT = sin(theta);
    float3 d = float3(sinT * cos(phi), cos(theta), sinT * sin(phi));
    float3 c = evalSkyAndClouds(d, params.sunDir.xyz, params.right.xyz, params.forward.xyz, params.preset, false, false);
    skyLUT[gid.y * params.lutW + gid.x] = float4(c, 1.0f);
}

inline float3 lookupSkyLUT(float3 d, device const float4* skyLUT, uint lutW, uint lutH) {
    float phi = atan2(d.z, d.x);
    float theta = acos(clamp(d.y, -1.0f, 1.0f));
    float u = (phi + M_PI_F) / (2.0f * M_PI_F) * float(lutW) - 0.5f;
    float v = theta / M_PI_F * float(lutH) - 0.5f;
    int w = int(lutW), h = int(lutH);
    int x0 = ((int(floor(u)) % w) + w) % w;
    int x1 = (x0 + 1) % w;
    int y0 = clamp(int(floor(v)), 0, h - 1);
    int y1 = min(y0 + 1, h - 1);
    float fx = u - floor(u), fy = v - floor(v);
    float3 c00 = skyLUT[y0 * w + x0].xyz;
    float3 c10 = skyLUT[y0 * w + x1].xyz;
    float3 c01 = skyLUT[y1 * w + x0].xyz;
    float3 c11 = skyLUT[y1 * w + x1].xyz;
    return mix(mix(c00, c10, fx), mix(c01, c11, fx), fy);
}

// MARK: - Ray Intersection

struct Hit {
    float t;
    float3 n;
    float3 sn;
    int prim;
};

inline void intersectPrim(GPUPrim p, float3 o, float3 d, float3 inv, thread Hit& hit, int idx) {
    const float eps = 1e-4f;
    float3 lo = p.loFlags.xyz;
    float3 hi = p.hiFlags.xyz;
    if (p.loFlags.w < 0.5f) {
        float3 t0 = (lo - o) * inv;
        float3 t1 = (hi - o) * inv;
        float3 tmin = min(t0, t1);
        float3 tmax = max(t0, t1);
        float tn = max(tmin.x, max(tmin.y, tmin.z));
        float tf = min(tmax.x, min(tmax.y, tmax.z));
        if (tn > tf || tn <= eps || tn >= hit.t) return;
        hit.t = tn; hit.prim = idx;
        float3 gn;
        if (tn == tmin.x) gn = float3(d.x > 0.0f ? -1.0f : 1.0f, 0.0f, 0.0f);
        else if (tn == tmin.y) gn = float3(0.0f, d.y > 0.0f ? -1.0f : 1.0f, 0.0f);
        else gn = float3(0.0f, 0.0f, d.z > 0.0f ? -1.0f : 1.0f);
        hit.n = gn; hit.sn = gn;
        return;
    }
    float cx = p.cyl.x, cz = p.cyl.y, r = p.cyl.z;
    float dx = o.x - cx, dz = o.z - cz;
    float a = d.x * d.x + d.z * d.z;
    float b = dx * d.x + dz * d.z;
    float c = dx * dx + dz * dz - r * r;
    float disc = b * b - a * c;
    if (a > 1e-9f && disc >= 0.0f) {
        float t = (-b - sqrt(disc)) / a;
        if (t > eps && t < hit.t) {
            float y = o.y + t * d.y;
            if (y >= lo.y && y <= hi.y) {
                hit.t = t; hit.prim = idx;
                float3 gn = float3(dx + t * d.x, 0.0f, dz + t * d.z) / r;
                hit.n = gn; hit.sn = gn;
            }
        }
    }
    if (d.y != 0.0f) {
        float capY = d.y < 0.0f ? hi.y : lo.y;
        float t = (capY - o.y) / d.y;
        if (t > eps && t < hit.t) {
            float qx = dx + t * d.x, qz = dz + t * d.z;
            if (qx * qx + qz * qz <= r * r) {
                hit.t = t; hit.prim = idx;
                float3 gn = float3(0.0f, d.y < 0.0f ? 1.0f : -1.0f, 0.0f);
                hit.n = gn; hit.sn = gn;
            }
        }
    }
}

inline Hit traceScene(
    float3 o, float3 d, float tmax,
    primitive_acceleration_structure rockAccel,
    device const float4* rockVerts,
    device const float4* rockNorms,
    device const GPUPrim* prims,
    device const GPUNode* nodes
) {
    Hit hit;
    hit.t = tmax;
    hit.n = float3(0.0f, 1.0f, 0.0f);
    hit.sn = hit.n;
    hit.prim = -1;

    ray r;
    r.origin = o;
    r.direction = d;
    r.min_distance = 1e-4f;
    r.max_distance = tmax;
    intersector<triangle_data> inter;
    inter.assume_geometry_type(geometry_type::triangle);
    inter.force_opacity(forced_opacity::opaque);
    auto res = inter.intersect(r, rockAccel);
    if (res.type == intersection_type::triangle && res.distance < hit.t) {
        hit.t = res.distance;
        hit.prim = -2;
        uint base = res.primitive_id * 3u;
        float3 v0 = rockVerts[base].xyz;
        float3 v1 = rockVerts[base + 1u].xyz;
        float3 v2 = rockVerts[base + 2u].xyz;
        float3 gn = normalize(cross(v1 - v0, v2 - v0));
        float2 bc = res.triangle_barycentric_coord;
        float3 sn = normalize(rockNorms[base].xyz * (1.0f - bc.x - bc.y)
                            + rockNorms[base + 1u].xyz * bc.x
                            + rockNorms[base + 2u].xyz * bc.y);
        if (dot(gn, d) > 0.0f) gn = -gn;
        if (dot(sn, gn) < 0.0f) sn = -sn;
        hit.n = gn;
        hit.sn = sn;
    }

    float3 inv = 1.0f / d;
    int stack[32];
    int sp = 0;
    stack[sp++] = 0;
    while (sp > 0) {
        int ni = stack[--sp];
        GPUNode node = nodes[ni];
        float3 t0 = (float3(node.loX, node.loY, node.loZ) - o) * inv;
        float3 t1 = (float3(node.hiX, node.hiY, node.hiZ) - o) * inv;
        float3 tmin = min(t0, t1), tmaxV = max(t0, t1);
        float tn = max(tmin.x, max(tmin.y, tmin.z));
        float tf = min(tmaxV.x, min(tmaxV.y, tmaxV.z));
        if (tn > tf || tf < 0.0f || tn > hit.t) continue;
        if (node.countOrRight > 0) {
            int end = node.start + node.countOrRight;
            for (int i = node.start; i < end; ++i) {
                intersectPrim(prims[i], o, d, inv, hit, i);
            }
        } else {
            stack[sp++] = -node.countOrRight;
            stack[sp++] = ni + 1;
        }
    }
    return hit;
}

inline bool occludedScene(
    float3 o, float3 d, float maxDist,
    primitive_acceleration_structure rockAccel,
    device const GPUPrim* prims,
    device const GPUNode* nodes
) {
    Hit hit;
    hit.t = maxDist;
    hit.prim = -1;
    float3 inv = 1.0f / d;
    int stack[32];
    int sp = 0;
    stack[sp++] = 0;
    while (sp > 0) {
        int ni = stack[--sp];
        GPUNode node = nodes[ni];
        float3 t0 = (float3(node.loX, node.loY, node.loZ) - o) * inv;
        float3 t1 = (float3(node.hiX, node.hiY, node.hiZ) - o) * inv;
        float3 tmin = min(t0, t1), tmaxV = max(t0, t1);
        float tn = max(tmin.x, max(tmin.y, tmin.z));
        float tf = min(tmaxV.x, min(tmaxV.y, tmaxV.z));
        if (tn > tf || tf < 0.0f || tn > hit.t) continue;
        if (node.countOrRight > 0) {
            int end = node.start + node.countOrRight;
            for (int i = node.start; i < end; ++i) {
                intersectPrim(prims[i], o, d, inv, hit, i);
                if (hit.t < maxDist) return true;
            }
        } else {
            stack[sp++] = -node.countOrRight;
            stack[sp++] = ni + 1;
        }
    }

    ray r;
    r.origin = o;
    r.direction = d;
    r.min_distance = 1e-4f;
    r.max_distance = maxDist;
    intersector<triangle_data> occ;
    occ.assume_geometry_type(geometry_type::triangle);
    occ.force_opacity(forced_opacity::opaque);
    occ.accept_any_intersection(true);
    auto res = occ.intersect(r, rockAccel);
    return res.type == intersection_type::triangle;
}

// MARK: - Materials

inline void basis(float3 n, thread float3& t, thread float3& b) {
    float s = n.z >= 0.0f ? 1.0f : -1.0f;
    float a = -1.0f / (s + n.z);
    float k = n.x * n.y * a;
    t = float3(1.0f + s * n.x * n.x * a, s * k, -s * n.x);
    b = float3(k, s + n.y * n.y * a, -n.y);
}

struct Surface {
    float3 albedo;
    float3 n;
    float f0;
    float rough;
};

inline float limestoneBumpHeight(float3 p) {
    float dip = 0.065f * p.x - 0.04f * p.z;
    float warp = fbm(p * 0.42f, 3) * 0.95f;
    float yw = p.y + dip + warp;

    float f1 = fract(yw * 1.85f);
    float bed1 = smoothstep(0.0f, 0.14f, f1) * (1.0f - smoothstep(0.82f, 1.0f, f1)) * 0.22f;
    float f2 = fract(yw * 5.6f + valueNoise(p * 1.9f) * 0.65f);
    float bed2 = smoothstep(0.0f, 0.16f, f2) * 0.085f;

    float fracMed = ridgedFbm(float3(p.x * 1.15f, p.y * 0.75f, p.z * 1.15f), 4) * 0.36f;
    float fracFine = ridgedFbm(p * 3.8f + float3(4.2f, 1.7f, 9.1f), 4) * 0.14f;

    float grit1 = (valueNoise(p * 12.5f) - 0.5f) * 0.048f;
    float grit2 = (valueNoise(p * 29.0f + float3(7.1f, 3.3f, 5.9f)) - 0.5f) * 0.026f;
    float grit3 = (valueNoise(p * 64.0f - float3(2.4f, 8.7f, 1.3f)) - 0.5f) * 0.013f;
    return bed1 + bed2 + fracMed + fracFine + grit1 + grit2 + grit3;
}

inline Surface shadeSurface(Hit hit, float3 p, device const GPUPrim* prims, uint preset) {
    Surface s;
    bool isWet = (preset == 3u);
    if (hit.prim == -2) {
        float3 n = hit.sn;
        const float e = 0.0065f;
        float h0 = limestoneBumpHeight(p);
        float gx = (limestoneBumpHeight(p + float3(e, 0.0f, 0.0f)) - h0) / e;
        float gy = (limestoneBumpHeight(p + float3(0.0f, e, 0.0f)) - h0) / e;
        float gz = (limestoneBumpHeight(p + float3(0.0f, 0.0f, e)) - h0) / e;
        float3 grad = float3(gx, gy, gz);
        float3 tangentGrad = grad - n * dot(grad, n);
        float gLen = length(tangentGrad);
        if (gLen > 3.2f) tangentGrad *= (3.2f / gLen);
        n = normalize(n - tangentGrad * 0.30f);

        float dip = 0.065f * p.x - 0.04f * p.z;
        float warp = fbm(p * 0.36f, 3) * 1.05f;
        float yw = p.y + dip + warp;

        float bedTone = fbm(float3(p.x * 0.14f, yw * 1.35f, p.z * 0.14f), 4);
        float fBed = fract(yw * 1.85f);
        float hairlineBedCrack = smoothstep(0.055f, 0.0f, min(fBed, 1.0f - fBed));

        float fissureNoise = fabs(2.0f * fbm(p * 2.2f + float3(warp, 0.0f, -warp), 4) - 1.0f);
        float hairlineFissure = smoothstep(0.055f, 0.0f, fissureNoise);

        float macro = fbm(p * 0.28f + float3(3.1f, 1.7f, 8.4f), 4);
        float medGrain = fbm(p * 4.5f + float3(1.3f, 6.2f, 4.7f), 4);
        float fineGrit = valueNoise(p * 18.0f) * 0.6f + valueNoise(p * 45.0f) * 0.4f;
        float microRidge = ridgedFbm(p * 1.4f, 4);

        float3 paleLimestone = float3(0.57f, 0.50f, 0.40f);
        float3 weatheredSlate = float3(0.28f, 0.28f, 0.28f);
        float3 warmOchre = float3(0.49f, 0.33f, 0.20f);
        float3 mineralPale = float3(0.70f, 0.64f, 0.54f);

        float3 albedo = mix(weatheredSlate, paleLimestone, smoothstep(0.24f, 0.78f, bedTone * 0.62f + macro * 0.50f));
        albedo = mix(albedo, warmOchre, smoothstep(0.54f, 0.86f, fbm(p * 0.45f + float3(12.0f, 4.0f, 2.0f), 4)) * 0.52f);
        albedo = mix(albedo, mineralPale, smoothstep(0.58f, 0.85f, microRidge) * 0.26f);
        albedo *= (0.82f + 0.34f * medGrain) * (0.90f + 0.20f * fineGrit);
        albedo *= 1.0f - 0.38f * hairlineBedCrack - 0.34f * hairlineFissure;

        float slopeUp = smoothstep(0.66f, 0.88f, hit.sn.y);
        float scrubNoise = fbm(p * 0.75f + float3(7.2f, 0.0f, 14.1f), 5);
        float awayFromTemple = smoothstep(5.5f, 7.6f, max(fabs(p.x), fabs(p.z)));
        float scrubMask = slopeUp * smoothstep(0.46f, 0.70f, scrubNoise) * awayFromTemple * smoothstep(-10.5f, -0.7f, p.y);
        float3 dryScrub = (preset == 1u)
            ? mix(float3(0.15f, 0.26f, 0.10f), float3(0.28f, 0.32f, 0.14f), fineGrit)
            : mix(float3(0.14f, 0.19f, 0.08f), float3(0.28f, 0.25f, 0.12f), fineGrit);
        albedo = mix(albedo, dryScrub, scrubMask * (preset == 1u ? 0.80f : 0.72f));
        albedo *= mix(0.60f, 1.05f, smoothstep(-12.5f, 0.0f, p.y));

        if (isWet) {
            // Rain-soaked stone is darker and glistens with sharp wet specular highlights!
            albedo *= 0.64f;
            s.f0 = 0.055f;
            s.rough = clamp(mix(0.16f + 0.22f * medGrain, 0.55f, scrubMask), 0.13f, 0.65f);
        } else {
            s.f0 = 0.035f;
            s.rough = clamp(mix(0.48f + 0.38f * medGrain, 0.92f, scrubMask), 0.42f, 0.94f);
        }
        s.albedo = clamp(albedo, float3(0.03f), float3(0.86f));
        s.n = n;
        return s;
    }

    GPUPrim prim = prims[hit.prim];
    bool isCyl = prim.loFlags.w > 0.5f;
    bool isFound = prim.hiFlags.w > 0.5f;
    int joints = int(prim.tintJoints.w + 0.5f);
    float3 n = hit.n;
    float3 baseCol = isFound ? float3(0.58f, 0.51f, 0.42f)
                   : (preset == 1u ? float3(0.86f, 0.82f, 0.75f) : float3(0.84f, 0.77f, 0.67f));
    float3 albedo = baseCol * prim.tintJoints.xyz;

    float fineStone = valueNoise(p * 18.0f) * 0.5f + valueNoise(p * 42.0f) * 0.5f;
    albedo *= (0.92f + 0.14f * fbm(p * 2.2f, 4)) * (0.96f + 0.08f * fineStone);
    float vein = fabs(sin((p.x * 0.8f + p.y * 1.3f + p.z * 0.6f) * 1.7f + fbm(p * 0.9f, 4) * 7.0f));
    albedo *= 1.0f - 0.24f * pow(1.0f - vein, 12.0f);

    if (p.y < 0.85f) {
        albedo = mix(albedo, float3(0.46f, 0.39f, 0.30f), smoothstep(0.85f, -0.35f, p.y) * 0.24f);
    }

    if (isCyl) {
        float flutes = prim.cyl.w;
        if (n.y == 0.0f && flutes > 0.0f) {
            float theta = atan2(n.z, n.x);
            float3 tangent = float3(-sin(theta), 0.0f, cos(theta));
            float phase = theta * flutes;
            n = normalize(n + tangent * (0.50f * sin(phase)));
            albedo *= 0.84f + 0.16f * (0.5f + 0.5f * cos(phase));
        }
    } else {
        float3 lo = prim.loFlags.xyz;
        float3 hi = prim.hiFlags.xyz;
        const float bevel = 0.046f;
        float3 bent = n;
        if (n.x == 0.0f) {
            float dLo = p.x - lo.x, dHi = hi.x - p.x;
            if (dLo < bevel) bent.x -= 1.0f - dLo / bevel;
            if (dHi < bevel) bent.x += 1.0f - dHi / bevel;
        }
        if (n.y == 0.0f) {
            float dLo = p.y - lo.y, dHi = hi.y - p.y;
            if (dLo < bevel) bent.y -= 1.0f - dLo / bevel;
            if (dHi < bevel) bent.y += 1.0f - dHi / bevel;
        }
        if (n.z == 0.0f) {
            float dLo = p.z - lo.z, dHi = hi.z - p.z;
            if (dLo < bevel) bent.z -= 1.0f - dLo / bevel;
            if (dHi < bevel) bent.z += 1.0f - dHi / bevel;
        }
        n = normalize(bent);

        if (joints != 0 && hit.n.y == 0.0f) {
            float along = hit.n.x != 0.0f ? p.z : p.x;
            float3 tangentH = hit.n.x != 0.0f ? float3(0.0f, 0.0f, 1.0f) : float3(1.0f, 0.0f, 0.0f);
            const float w = 0.017f;
            bool groove = false;
            float bumpY = 0.0f, bumpH = 0.0f;
            if (joints == 1) {
                const float h = 0.5f;
                float fy = (p.y - lo.y) / h;
                float course = floor(fy);
                float f = fract(fy);
                float wr = w / h;
                if (f < wr) { groove = true; bumpY = -0.55f * (1.0f - f / wr); }
                else if (f > 1.0f - wr) { groove = true; bumpY = 0.55f * (1.0f - (1.0f - f) / wr); }
                const float len = 1.15f;
                float fu = fract((along + fmod(course, 2.0f) * len * 0.5f) / len);
                float wu = w / len;
                if (fu < wu) { groove = true; bumpH = -0.45f * (1.0f - fu / wu); }
                else if (fu > 1.0f - wu) { groove = true; bumpH = 0.45f * (1.0f - (1.0f - fu) / wu); }
            } else {
                const float len = 0.85f;
                float course = round(lo.y / 0.25f);
                float fu = fract((along + fmod(course, 2.0f) * len * 0.5f) / len);
                float wu = w / len;
                if (fu < wu) { groove = true; bumpH = -0.45f * (1.0f - fu / wu); }
                else if (fu > 1.0f - wu) { groove = true; bumpH = 0.45f * (1.0f - (1.0f - fu) / wu); }
            }
            if (groove) {
                albedo *= 0.65f;
                n = normalize(n + float3(0.0f, bumpY, 0.0f) + tangentH * bumpH);
            }
        }
    }

    if (isFound) {
        float3 t, b;
        basis(n, t, b);
        float g1 = (valueNoise(p * 16.0f) - 0.5f) * 0.16f;
        float g2 = (valueNoise(p * 16.0f + float3(5.0f, 3.0f, 7.0f)) - 0.5f) * 0.16f;
        n = normalize(n + t * g1 + b * g2);
    }

    if (isWet) {
        albedo *= 0.82f;
        s.f0 = 0.06f;
        s.rough = isFound ? 0.24f : 0.13f;
    } else {
        s.f0 = 0.04f;
        s.rough = isFound ? 0.64f : 0.28f;
    }
    s.albedo = min(albedo, float3(0.90f));
    s.n = n;
    return s;
}

inline float3 sampleCone(float3 axis, float halfAngle, thread Rng& rng) {
    float cosMax = cos(halfAngle);
    float z = 1.0f - rng.next() * (1.0f - cosMax);
    float r = sqrt(max(0.0f, 1.0f - z * z));
    float phi = 2.0f * M_PI_F * rng.next();
    float3 t, b;
    basis(axis, t, b);
    return normalize(t * (r * cos(phi)) + b * (r * sin(phi)) + axis * z);
}

inline float3 evalBRDF(Surface surf, float3 ns, float3 wi, float3 wo, float cosI, float cs, float fresnel) {
    float3 h = normalize(wi + wo);
    float a2 = surf.rough * surf.rough;
    float ch = max(dot(ns, h), 0.0f);
    float denom = ch * ch * (a2 - 1.0f) + 1.0f;
    float ggx = a2 / (M_PI_F * denom * denom);
    float fh = surf.f0 + (1.0f - surf.f0) * pow(1.0f - max(dot(wi, h), 0.0f), 5.0f);
    float spec = fh * ggx / (4.0f * max(cosI, 0.06f) * max(cs, 0.04f));
    return surf.albedo * ((1.0f - fresnel) / M_PI_F) + float3(min(spec, 10.0f));
}

inline float tileDistance(float x, float y, float scale) {
    float halfW = 412.0f * scale, radius = 185.0f * scale;
    float qx = fabs(x - 512.0f * scale) - (halfW - radius);
    float qy = fabs(y - 512.0f * scale) - (halfW - radius);
    float outside = length(float2(max(qx, 0.0f), max(qy, 0.0f)));
    return outside + min(max(qx, qy), 0.0f) - radius;
}

// MARK: - Main Path Tracing Batch Kernel

kernel void traceBatch(
    constant GPUParams& params [[buffer(0)]],
    primitive_acceleration_structure rockAccel [[buffer(1)]],
    device const float4* rockVerts [[buffer(2)]],
    device const float4* rockNorms [[buffer(3)]],
    device const GPUPrim* prims [[buffer(4)]],
    device const GPUNode* nodes [[buffer(5)]],
    device const float4* skyLUT [[buffer(6)]],
    device float4* accum [[buffer(7)]],
    uint2 gid [[thread_position_in_grid]]
) {
    if (gid.x >= params.size || gid.y >= params.size) return;
    float scale = params.tile.x;
    float px = float(gid.x) + 0.5f, py = float(gid.y) + 0.5f;
    if (params.fullBleed == 0u) {
        float dTile = tileDistance(px, py, scale);
        if (0.5f - dTile <= 0.0f) return;
    }

    uint idx = gid.y * params.size + gid.x;
    Rng shiftRng;
    shiftRng.s = (gid.y * 1973u + gid.x * 9277u + 26699u) | 1u;
    float shiftX = shiftRng.next();
    float shiftY = shiftRng.next();

    Rng rng;
    rng.s = (gid.y * 7919u + gid.x * 104729u + params.sppStart * 3571u + 137u) | 1u;

    float tileOrigin = params.tile.y;
    float tileSize = params.tile.z;
    float tanHalf = params.tile.w;
    float3 eye = params.eye.xyz;
    float3 fwd = params.forward.xyz;
    float3 right = params.right.xyz;
    float3 up = params.up.xyz;
    float3 sunDir = params.sunDir.xyz;
    float sunRad = params.sunDir.w;
    float3 sunColor = params.sunColor.xyz;

    // Warm amber interior torch/brazier lights tucked inside the colonnade walkway for Night!
    const int NUM_TORCHES = 7;
    const float3 torches[NUM_TORCHES] = {
        float3(-2.6f, 5.15f, 2.86f),
        float3(-0.9f, 5.15f, 2.86f),
        float3( 0.9f, 5.15f, 2.86f),
        float3( 2.6f, 5.15f, 2.86f),
        float3( 3.66f, 5.15f, 1.80f),
        float3( 3.66f, 5.15f, 0.00f),
        float3( 3.66f, 5.15f, -1.80f)
    };
    const float3 torchEmit = float3(1.0f, 0.38f, 0.07f) * 3.8f;

    float3 batchSum = float3(0.0f);
    for (uint b = 0; b < params.sppBatch; ++b) {
        uint sIdx = params.sppStart + b;
        float jx = fract(shiftX + float(sIdx) * 0.7548776662f) - 0.5f;
        float jy = fract(shiftY + float(sIdx) * 0.5698402910f) - 0.5f;
        float sx = px + jx * 0.88f;
        float sy = py + jy * 0.88f;
        float u = (sx - tileOrigin) / tileSize * 2.0f - 1.0f;
        float v = 1.0f - (sy - tileOrigin) / tileSize * 2.0f;
        float3 dir0 = normalize(fwd + right * (u * tanHalf) + up * (v * tanHalf));

        float3 o = eye, d = dir0;
        float3 throughput = float3(1.0f), sum = float3(0.0f);
        float firstHitT = INFINITY;

        for (int depth = 0; depth < 6; ++depth) {
            Hit hit = traceScene(o, d, INFINITY, rockAccel, rockVerts, rockNorms, prims, nodes);
            if (isinf(hit.t)) {
                float3 sky = (depth == 0)
                    ? evalSkyAndClouds(d, sunDir, right, fwd, params.preset, true, true)
                    : lookupSkyLUT(d, skyLUT, params.lutW, params.lutH);
                sum += throughput * sky;
                break;
            }
            if (depth == 0) firstHitT = hit.t;

            float3 p = o + d * hit.t;
            float3 ng = hit.n;
            Surface surf = shadeSurface(hit, p, prims, params.preset);
            float3 ns = dot(surf.n, -d) > 0.0f ? surf.n : ng;
            float cosI = max(dot(ns, -d), 0.0f);
            float fresnel = surf.f0 + (1.0f - surf.f0) * pow(1.0f - cosI, 5.0f);
            float3 offset = p + ng * 2.0e-3f;

            // Primary directional light (Sun / Moon / Lightning Flash)
            float3 wi = sampleCone(sunDir, sunRad, rng);
            float cs = dot(ns, wi);
            if (cs > 0.0f && dot(ng, wi) > 0.0f && !occludedScene(offset, wi, 1e6f, rockAccel, prims, nodes)) {
                float3 brdf = evalBRDF(surf, ns, wi, -d, cosI, cs, fresnel);
                sum += throughput * brdf * sunColor * cs;
            }

            // Night preset: evaluate ALL 7 interior amber torches directly for zero-firefly silky firelight!
            if (params.preset == 2u && depth < 3) {
                for (int ti = 0; ti < NUM_TORCHES; ++ti) {
                    float3 jitterL = float3(rng.next() - 0.5f, rng.next() - 0.5f, rng.next() - 0.5f) * 0.24f;
                    float3 lp = torches[ti] + jitterL;
                    float3 toL = lp - p;
                    float dist2 = dot(toL, toL);
                    if (dist2 > 225.0f) continue;
                    float dist = sqrt(dist2);
                    float3 wl = toL / dist;
                    float csl = dot(ns, wl);
                    if (csl > 0.0f && dot(ng, wl) > 0.0f) {
                        if (!occludedScene(offset, wl, dist - 0.05f, rockAccel, prims, nodes)) {
                            float3 brdf = evalBRDF(surf, ns, wl, -d, cosI, csl, fresnel);
                            float atten = 1.0f / (dist2 + 0.55f);
                            sum += throughput * brdf * torchEmit * (csl * atten);
                        }
                    }
                }
            }

            float3 tB, bB;
            basis(ns, tB, bB);
            if (rng.next() < fresnel) {
                float u1 = rng.next(), u2 = rng.next();
                float theta = atan(surf.rough * sqrt(u1 / max(1.0f - u1, 1e-6f)));
                float phi = 2.0f * M_PI_F * u2;
                float3 h = tB * (sin(theta) * cos(phi)) + bB * (sin(theta) * sin(phi)) + ns * cos(theta);
                d = d - 2.0f * dot(d, h) * h;
                if (dot(d, ng) <= 0.0f) break;
            } else {
                float r1 = rng.next(), r2 = rng.next();
                float sr = sqrt(r1), phi = 2.0f * M_PI_F * r2;
                d = normalize(tB * (sr * cos(phi)) + bB * (sr * sin(phi)) + ns * sqrt(max(0.0f, 1.0f - r1)));
                if (dot(d, ng) <= 0.0f) break;
                throughput *= surf.albedo;
            }
            o = offset;
            if (depth >= 2) {
                float keep = clamp(max(throughput.x, max(throughput.y, throughput.z)), 0.05f, 0.95f);
                if (rng.next() > keep) break;
                throughput /= keep;
            }
        }

        if (!isinf(firstHitT)) {
            if (params.preset == 1u) {
                float fog = 1.0f - exp(-max(firstHitT - 22.0f, 0.0f) * 0.0022f);
                sum = mix(sum, float3(0.45f, 0.68f, 0.94f) * 0.72f, clamp(fog, 0.0f, 0.35f));
            } else if (params.preset == 2u) {
                float fog = 1.0f - exp(-max(firstHitT - 20.0f, 0.0f) * 0.0040f);
                sum = mix(sum, float3(0.025f, 0.042f, 0.088f), clamp(fog, 0.0f, 0.36f));
            } else if (params.preset == 3u) {
                float fog = 1.0f - exp(-max(firstHitT - 16.0f, 0.0f) * 0.0068f);
                float mu = clamp(0.5f + 0.5f * dot(dir0, sunDir), 0.0f, 1.0f);
                float3 stormMist = mix(float3(0.04f, 0.06f, 0.11f), float3(0.20f, 0.30f, 0.52f), pow(mu, 2.0f));
                sum = mix(sum, stormMist, clamp(fog, 0.0f, 0.45f));
            } else {
                float fog = 1.0f - exp(-max(firstHitT - 22.0f, 0.0f) * 0.0038f);
                float mu = clamp(0.5f + 0.5f * dot(dir0, sunDir), 0.0f, 1.0f);
                float3 fogCol = mix(float3(0.18f, 0.26f, 0.48f), float3(1.30f, 0.62f, 0.20f), pow(mu, 2.0f)) * 0.52f;
                sum = mix(sum, fogCol, clamp(fog, 0.0f, 0.40f));
            }
        }

        // Ultra-fine misty sheets of gale-driven rain catching the lightning flash in Storm mode
        if (params.preset == 3u) {
            float rainCoordX = u * 220.0f + v * 52.0f;
            float rainCoordY = v * 20.0f;
            int rx = int(floor(rainCoordX)), ry = int(floor(rainCoordY));
            float h = hash3(rx, ry, 517);
            if (h > 0.94f) {
                float fx = fract(rainCoordX) - 0.5f;
                float fy = fract(rainCoordY) - 0.5f;
                float streak = exp(-fx * fx * 140.0f) * exp(-fy * fy * 6.0f);
                float litSide = smoothstep(0.55f, -0.75f, u);
                sum += float3(0.45f, 0.64f, 1.10f) * streak * (0.025f + 0.085f * litSide);
            }
        }

        batchSum += min(sum, float3(22.0f));
    }

    if (params.sppStart == 0u) {
        accum[idx] = float4(batchSum, 0.0f);
    } else {
        accum[idx] += float4(batchSum, 0.0f);
    }
}

// MARK: - Final Resolve

inline float3 aces(float3 x) {
    return clamp((x * (2.51f * x + 0.03f)) / (x * (2.43f * x + 0.59f) + 0.14f), 0.0f, 1.0f);
}

inline float srgb(float c) {
    return c <= 0.0031308f ? 12.92f * c : 1.055f * pow(c, 1.0f / 2.4f) - 0.055f;
}

kernel void resolveImage(
    constant GPUParams& params [[buffer(0)]],
    device const float4* accum [[buffer(1)]],
    device uchar4* outPixels [[buffer(2)]],
    uint2 gid [[thread_position_in_grid]]
) {
    if (gid.x >= params.size || gid.y >= params.size) return;
    uint idx = gid.y * params.size + gid.x;
    float scale = params.tile.x;
    float px = float(gid.x) + 0.5f, py = float(gid.y) + 0.5f;
    float dTile = params.fullBleed == 0u ? tileDistance(px, py, scale) : -1000.0f;
    float coverage = params.fullBleed == 0u ? clamp(0.5f - dTile, 0.0f, 1.0f) : 1.0f;

    float3 rgb = float3(0.0f);
    if (coverage > 0.0f) {
        float3 linear = accum[idx].xyz / float(params.sppTotal) * params.sunColor.w;
        rgb = aces(linear);
        rgb = float3(srgb(rgb.x), srgb(rgb.y), srgb(rgb.z));
        if (params.fullBleed == 0u) {
            float rim = max(0.0f, 1.0f - fabs(dTile + 1.5f * scale) / (1.2f * max(scale, 0.5f))) * 0.10f;
            rgb += (float3(1.0f) - rgb) * rim;
        }
    }

    Rng rng;
    rng.s = (gid.y * 131071u + gid.x * 524287u + 17u) | 1u;
    float3 dither = float3(rng.next() - 0.5f, rng.next() - 0.5f, rng.next() - 0.5f) * (1.0f / 255.0f);
    float3 outC = clamp((rgb * coverage + dither) * 255.0f, 0.0f, 255.0f);
    outPixels[idx] = uchar4(uchar(round(outC.x)), uchar(round(outC.y)), uchar(round(outC.z)), uchar(round(coverage * 255.0f)));
}
"""#

// MARK: - Main

let args = CommandLine.arguments
guard args.count >= 2 else {
    FileHandle.standardError.write("usage: render-icon-promontory <out.png> [size=1024] [spp=1024]\n".data(using: .utf8)!)
    exit(1)
}
let size = args.count > 2 ? Int(args[2]) ?? 1024 : 1024
let spp = args.count > 3 ? Int(args[3]) ?? 1024 : 1024
let env = ProcessInfo.processInfo.environment
let presetName = env["PRESET"] ?? "golden-hour"
let preset: Preset
switch presetName {
case "midday", "cumulus": preset = .midday
case "night", "moonlit": preset = .night
case "storm", "lightning": preset = .storm
default: preset = .goldenHour
}

guard let device = MTLCreateSystemDefaultDevice(), let queue = device.makeCommandQueue() else {
    FileHandle.standardError.write("error: no Metal GPU device available\n".data(using: .utf8)!)
    exit(1)
}
guard device.supportsRaytracing else {
    FileHandle.standardError.write("error: Metal device '\(device.name)' does not support hardware raytracing\n".data(using: .utf8)!)
    exit(1)
}

let t0 = Date()
var prims = buildMausoleum()
let primNodes = buildPrimBVH(&prims)
let (rockVerts, rockNorms) = buildPromontoryBuffers()
let triCount = rockVerts.count / 3

let library: MTLLibrary
do {
    library = try device.makeLibrary(source: metalSource, options: nil)
} catch {
    FileHandle.standardError.write("Metal shader compile error:\n\(error)\n".data(using: .utf8)!)
    exit(1)
}

let skyPipe = try device.makeComputePipelineState(function: library.makeFunction(name: "buildSkyLUT")!)
let tracePipe = try device.makeComputePipelineState(function: library.makeFunction(name: "traceBatch")!)
let resolvePipe = try device.makeComputePipelineState(function: library.makeFunction(name: "resolveImage")!)

let rockVertBuf = device.makeBuffer(bytes: rockVerts, length: rockVerts.count * MemoryLayout<V4>.stride, options: .storageModeShared)!
let rockNormBuf = device.makeBuffer(bytes: rockNorms, length: rockNorms.count * MemoryLayout<V4>.stride, options: .storageModeShared)!
let primBuf = device.makeBuffer(bytes: prims, length: prims.count * MemoryLayout<GPUPrim>.stride, options: .storageModeShared)!
let nodeBuf = device.makeBuffer(bytes: primNodes, length: primNodes.count * MemoryLayout<GPUNode>.stride, options: .storageModeShared)!

let geomDesc = MTLAccelerationStructureTriangleGeometryDescriptor()
geomDesc.vertexBuffer = rockVertBuf
geomDesc.vertexFormat = .float3
geomDesc.vertexStride = MemoryLayout<V4>.stride
geomDesc.triangleCount = triCount

let accelDesc = MTLPrimitiveAccelerationStructureDescriptor()
accelDesc.geometryDescriptors = [geomDesc]
let accelSizes = device.accelerationStructureSizes(descriptor: accelDesc)
let rockAccel = device.makeAccelerationStructure(size: accelSizes.accelerationStructureSize)!
let scratchBuf = device.makeBuffer(length: accelSizes.buildScratchBufferSize, options: .storageModePrivate)!

let lutW: UInt32 = 512, lutH: UInt32 = 256
let skyLUTBuf = device.makeBuffer(length: Int(lutW * lutH) * MemoryLayout<V4>.stride, options: .storageModePrivate)!
let accumBuf = device.makeBuffer(length: size * size * MemoryLayout<V4>.stride, options: .storageModePrivate)!
let outBuf = device.makeBuffer(length: size * size * 4, options: .storageModeShared)!

let defaultSunAz: Float
let defaultSunEl: Float
let defaultExposure: Float
let defaultSunRadDeg: Float
switch preset {
case .goldenHour: defaultSunAz = -73.0; defaultSunEl = 8.0; defaultExposure = 0.84; defaultSunRadDeg = 0.36
case .midday:     defaultSunAz = 115.0; defaultSunEl = 54.0; defaultExposure = 0.66; defaultSunRadDeg = 0.36
case .night:      defaultSunAz = 108.0; defaultSunEl = 36.0; defaultExposure = 1.25; defaultSunRadDeg = 0.65
case .storm:      defaultSunAz = -74.0; defaultSunEl = 24.0; defaultExposure = 0.92; defaultSunRadDeg = 1.80
}

let sunAzDeg = Float(env["SUN_AZ"] ?? "") ?? defaultSunAz
let sunElDeg = Float(env["SUN_EL"] ?? "") ?? defaultSunEl
let sunAz = sunAzDeg * .pi / 180, sunEl = sunElDeg * .pi / 180
let sunDir = simd_normalize(V(cos(sunEl) * sin(sunAz), sin(sunEl), cos(sunEl) * cos(sunAz)))
let sunCol = computeSunColor(sunDir: sunDir, preset: preset)

let yawDeg = Float(env["CAM_YAW"] ?? "") ?? 41.0
let elDeg = Float(env["CAM_EL"] ?? "") ?? -1.6
let dist = Float(env["CAM_DIST"] ?? "") ?? 34.2
let targetY = Float(env["TARGET_Y"] ?? "") ?? 3.30
let fovDeg = Float(env["FOV"] ?? "") ?? 17.2
let exposure = Float(env["EXPOSURE"] ?? "") ?? defaultExposure
let batchSize = max(1, Int(env["BATCH"] ?? "") ?? 32)

let yaw = yawDeg * .pi / 180, elevation = elDeg * .pi / 180
let target = V(0, targetY, 0)
let eye = target + dist * V(cos(elevation) * sin(yaw), sin(elevation), cos(elevation) * cos(yaw))
let forward = simd_normalize(target - eye)
let right = simd_normalize(simd_cross(forward, V(0, 1, 0)))
let up = simd_cross(right, forward)
let tanHalf = tan(fovDeg * .pi / 180)
let scale = Float(size) / 1024
let fullBleed = env["FULL_BLEED"] == "1"
let tileFrac = Float(env["TILE_FRAC"] ?? "") ?? (824.0 / 1024.0)
let tileSize = fullBleed ? Float(size) * tileFrac : 824 * scale
let tileOrigin = fullBleed ? (Float(size) - tileSize) * 0.5 : 100 * scale

var params = GPUParams(
    eye: V4(eye.x, eye.y, eye.z, 0),
    forward: V4(forward.x, forward.y, forward.z, 0),
    right: V4(right.x, right.y, right.z, 0),
    up: V4(up.x, up.y, up.z, 0),
    sunDir: V4(sunDir.x, sunDir.y, sunDir.z, defaultSunRadDeg * .pi / 180),
    sunColor: V4(sunCol.x, sunCol.y, sunCol.z, exposure),
    tile: V4(scale, tileOrigin, tileSize, tanHalf),
    size: UInt32(size),
    sppTotal: UInt32(spp),
    sppStart: 0,
    sppBatch: UInt32(batchSize),
    lutW: lutW,
    lutH: lutH,
    preset: preset.rawValue,
    fullBleed: fullBleed ? 1 : 0
)

do {
    let cmd = queue.makeCommandBuffer()!
    let aenc = cmd.makeAccelerationStructureCommandEncoder()!
    aenc.build(accelerationStructure: rockAccel, descriptor: accelDesc, scratchBuffer: scratchBuf, scratchBufferOffset: 0)
    aenc.endEncoding()

    let senc = cmd.makeComputeCommandEncoder()!
    senc.setComputePipelineState(skyPipe)
    senc.setBytes(&params, length: MemoryLayout<GPUParams>.stride, index: 0)
    senc.setBuffer(skyLUTBuf, offset: 0, index: 1)
    senc.dispatchThreads(MTLSize(width: Int(lutW), height: Int(lutH), depth: 1),
                         threadsPerThreadgroup: MTLSize(width: 16, height: 16, depth: 1))
    senc.endEncoding()
    cmd.commit()
    cmd.waitUntilCompleted()
    if let err = cmd.error { fatalError("GPU setup error: \(err)") }
}
let setupTime = Date().timeIntervalSince(t0)

let renderStart = Date()
let tgSize = MTLSize(width: 16, height: 16, depth: 1)
let gridSize = MTLSize(width: size, height: size, depth: 1)

var done = 0
while done < spp {
    let cur = min(batchSize, spp - done)
    params.sppStart = UInt32(done)
    params.sppBatch = UInt32(cur)
    let cmd = queue.makeCommandBuffer()!
    let enc = cmd.makeComputeCommandEncoder()!
    enc.setComputePipelineState(tracePipe)
    enc.setBytes(&params, length: MemoryLayout<GPUParams>.stride, index: 0)
    enc.setAccelerationStructure(rockAccel, bufferIndex: 1)
    enc.setBuffer(rockVertBuf, offset: 0, index: 2)
    enc.setBuffer(rockNormBuf, offset: 0, index: 3)
    enc.setBuffer(primBuf, offset: 0, index: 4)
    enc.setBuffer(nodeBuf, offset: 0, index: 5)
    enc.setBuffer(skyLUTBuf, offset: 0, index: 6)
    enc.setBuffer(accumBuf, offset: 0, index: 7)
    enc.dispatchThreads(gridSize, threadsPerThreadgroup: tgSize)
    enc.endEncoding()
    cmd.commit()
    cmd.waitUntilCompleted()
    if let err = cmd.error { fatalError("GPU trace error: \(err)") }
    done += cur
}

do {
    let cmd = queue.makeCommandBuffer()!
    let enc = cmd.makeComputeCommandEncoder()!
    enc.setComputePipelineState(resolvePipe)
    enc.setBytes(&params, length: MemoryLayout<GPUParams>.stride, index: 0)
    enc.setBuffer(accumBuf, offset: 0, index: 1)
    enc.setBuffer(outBuf, offset: 0, index: 2)
    enc.dispatchThreads(gridSize, threadsPerThreadgroup: tgSize)
    enc.endEncoding()
    cmd.commit()
    cmd.waitUntilCompleted()
    if let err = cmd.error { fatalError("GPU resolve error: \(err)") }
}
let renderTime = Date().timeIntervalSince(renderStart)

guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
    bytesPerRow: size * 4, bitsPerPixel: 32),
    let data = rep.bitmapData
else { exit(1) }
data.update(from: outBuf.contents().assumingMemoryBound(to: UInt8.self), count: size * size * 4)
guard let png = rep.representation(using: .png, properties: [:]) else { exit(1) }
try png.write(to: URL(fileURLWithPath: args[1]))
print(String(format: "[%@ | %@] setup %.2fs (%d tris), rendered %dpx at %d spp in %.2fs",
             device.name, presetName, setupTime, triCount, size, spp, renderTime))
