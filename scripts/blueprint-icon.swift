// Turn the rendered app icon into a blueprint of itself, for Halicarnassium
// (the copy built from source): the temple's edges as white lines on
// blueprint blue, over a faint grid, inside the same tile.
//
// Usage: blueprint-icon <in.png> <out.png>   (make-icons.sh runs it on the render)
// Build: swiftc -O scripts/blueprint-icon.swift -o blueprint-icon
import AppKit
import Foundation

let args = CommandLine.arguments
guard args.count == 3,
      let source = NSImage(contentsOfFile: args[1]),
      let cg = source.cgImage(forProposedRect: nil, context: nil, hints: nil)
else {
    FileHandle.standardError.write("usage: blueprint-icon <in.png> <out.png>\n".data(using: .utf8)!)
    exit(2)
}

let w = cg.width, h = cg.height
let space = CGColorSpace(name: CGColorSpace.sRGB)!

/// The image as straight RGBA floats, row 0 at the top.
func pixels(_ image: CGImage) -> [Float] {
    var bytes = [UInt8](repeating: 0, count: w * h * 4)
    let ctx = CGContext(data: &bytes, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                        space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
    return bytes.map { Float($0) / 255 }
}

let src = pixels(cg)
let alpha = (0..<(w * h)).map { src[$0 * 4 + 3] }
// Luminance (premultiplied, so outside the tile it's 0 like the dark background).
var lum = (0..<(w * h)).map { i in
    0.2126 * src[i * 4] + 0.7152 * src[i * 4 + 1] + 0.0722 * src[i * 4 + 2]
}

/// A box blur, to keep the marble's grain out of the lines.
func blur(_ v: [Float], radius r: Int) -> [Float] {
    var tmp = v, out = v
    for y in 0..<h {
        for x in 0..<w {
            var s: Float = 0, n: Float = 0
            for dx in -r...r where x + dx >= 0 && x + dx < w { s += v[y * w + x + dx]; n += 1 }
            tmp[y * w + x] = s / n
        }
    }
    for y in 0..<h {
        for x in 0..<w {
            var s: Float = 0, n: Float = 0
            for dy in -r...r where y + dy >= 0 && y + dy < h { s += tmp[(y + dy) * w + x]; n += 1 }
            out[y * w + x] = s / n
        }
    }
    return out
}

let scale = Float(w) / 1024
lum = blur(lum, radius: max(1, Int(2 * scale)))
// Edges on a log scale, so the shaded side draws as clearly as the lit one.
let light = lum
lum = lum.map { log2($0 + 0.03) / 4 }

// Sobel: how sharply the light changes, i.e. where an edge is.
var edge = [Float](repeating: 0, count: w * h)
for y in 1..<(h - 1) {
    for x in 1..<(w - 1) {
        @inline(__always) func l(_ dx: Int, _ dy: Int) -> Float { lum[(y + dy) * w + x + dx] }
        let gx = (l(1, -1) + 2 * l(1, 0) + l(1, 1)) - (l(-1, -1) + 2 * l(-1, 0) + l(-1, 1))
        let gy = (l(-1, 1) + 2 * l(0, 1) + l(1, 1)) - (l(-1, -1) + 2 * l(0, -1) + l(1, -1))
        edge[y * w + x] = (gx * gx + gy * gy).squareRoot()
    }
}
@inline(__always) func smoothstep(_ a: Float, _ b: Float, _ x: Float) -> Float {
    let t = min(max((x - a) / (b - a), 0), 1)
    return t * t * (3 - 2 * t)
}
// The temple itself (light marble against the dark ground), for a faint wash.
let body = blur(light.map { smoothstep(0.05, 0.14, $0) }, radius: max(1, Int(scale)))

// Blueprint blue, a little lighter toward the top.
let top: (Float, Float, Float) = (0.16, 0.37, 0.66)
let bottom: (Float, Float, Float) = (0.07, 0.22, 0.46)
let cell = Float(w) / 32

var out = [UInt8](repeating: 0, count: w * h * 4)
for y in 0..<h {
    for x in 0..<w {
        let i = y * w + x
        let t = Float(y) / Float(h - 1)
        var r = top.0 + (bottom.0 - top.0) * t
        var g = top.1 + (bottom.1 - top.1) * t
        var b = top.2 + (bottom.2 - top.2) * t
        // The grid: thin lines every cell, stronger every fourth.
        let fx = Float(x).truncatingRemainder(dividingBy: cell)
        let fy = Float(y).truncatingRemainder(dividingBy: cell)
        let onLine = fx < 1.2 * scale || fy < 1.2 * scale
        let major = (Int(Float(x) / cell) % 4 == 0 && fx < 1.2 * scale)
            || (Int(Float(y) / cell) % 4 == 0 && fy < 1.2 * scale)
        let grid: Float = major ? 0.16 : (onLine ? 0.07 : 0)
        let wash = body[i] * 0.10
        let line = smoothstep(0.10, 0.45, edge[i])
        let white = min(1, grid + wash + line * 0.95)
        r += (1 - r) * white
        g += (1 - g) * white
        b += (1 - b) * white
        let a = alpha[i]
        out[i * 4] = UInt8(min(max(r * a, 0), 1) * 255)
        out[i * 4 + 1] = UInt8(min(max(g * a, 0), 1) * 255)
        out[i * 4 + 2] = UInt8(min(max(b * a, 0), 1) * 255)
        out[i * 4 + 3] = UInt8(min(max(a, 0), 1) * 255)
    }
}

let ctx = CGContext(data: &out, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                    space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
let rep = NSBitmapImageRep(cgImage: ctx.makeImage()!)
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: args[2]))
