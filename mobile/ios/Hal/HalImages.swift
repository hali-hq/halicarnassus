import CryptoKit
import ImageIO
import SwiftUI
import UIKit

/// Pictures a Mac hands out by ref (attachments, screenshots tools took, web
/// pictures replies link to), fetched through its core and kept: decoded in
/// memory for the run (under a byte budget), and their bytes on disk
/// (Caches, at most `diskLimit`, oldest read first out) so a transcript's
/// screenshots load once (Android's `HalImageFetcher` with Coil's caches).
/// Each picture is decoded no larger than where it shows needs.
@MainActor
final class HalImages {
    static let shared = HalImages()

    /// The disk cache's size, as Android's.
    nonisolated static let diskLimit = 64 * 1024 * 1024

    private let memory = NSCache<NSString, UIImage>()
    private var loading: [String: Fetch] = [:]
    private nonisolated static let folder: URL? = FileManager.default
        .urls(for: .cachesDirectory, in: .userDomainMask).first?
        .appendingPathComponent("hal-images", isDirectory: true)
    /// Disk writes and pruning, one at a time.
    private nonisolated static let disk = DispatchQueue(label: "hal-images", qos: .utility)

    /// One fetch and decode, shared by the views waiting for it; cancelled
    /// once none is.
    private final class Fetch {
        let task: Task<UIImage?, Never>
        var waiting = 0
        var cancelled = false

        init(task: Task<UIImage?, Never>) { self.task = task }
    }

    private init() {
        memory.totalCostLimit = 96 * 1024 * 1024
    }

    /// The picture already decoded this run at `maxPixels`, if it is.
    func cached(_ ref: String, hostId: String, maxPixels: CGFloat, thumbnail: Bool = false) -> UIImage? {
        memory.object(forKey: Self.key(ref, hostId, maxPixels, Self.asked(maxPixels, thumbnail)) as NSString)
    }

    /// The picture `ref` on `machine`'s Mac, its longest side at most
    /// `maxPixels`; nil when it can't be had (or the caller was cancelled).
    /// `thumbnail`: ask the Mac for a small one (see `thumbnailPixels`),
    /// cached apart from the whole picture, which only the viewer fetches.
    func load(_ ref: String, from machine: Machine, maxPixels: CGFloat, thumbnail: Bool = false) async -> UIImage? {
        let hostId = machine.hostId
        let maxPx = Self.asked(maxPixels, thumbnail)
        let key = Self.key(ref, hostId, maxPixels, maxPx)
        if let image = memory.object(forKey: key as NSString) { return image }
        let fetch: Fetch
        if let running = loading[key], !running.cancelled {
            fetch = running
        } else {
            let file = Self.file(ref, hostId: hostId, maxPx: maxPx)
            fetch = Fetch(
                task: Task { @MainActor in
                    defer { loading[key] = nil }
                    // The disk first, off the main actor.
                    var bytes: (Data, Float)? = await Self.read(file)
                    if bytes == nil {
                        guard let data = try? await machine.image(ref, maxPx: maxPx), !Task.isCancelled else {
                            return nil
                        }
                        bytes = (data.bytes, data.scale)
                        if let file { Self.write(data.bytes, scale: data.scale, to: file) }
                    }
                    guard let (data, scale) = bytes, !Task.isCancelled,
                        let image = await Self.decode(data, scale: scale, maxPixels: maxPixels)
                    else { return nil }
                    memory.setObject(image, forKey: key as NSString, cost: Self.cost(image))
                    return image
                })
            loading[key] = fetch
        }
        fetch.waiting += 1
        return await withTaskCancellationHandler {
            let image = await fetch.task.value
            if !Task.isCancelled { fetch.waiting -= 1 }
            return image
        } onCancel: {
            Task { @MainActor in
                fetch.waiting -= 1
                // Nobody left waiting for it: stop fetching and decoding.
                if fetch.waiting <= 0 {
                    fetch.cancelled = true
                    fetch.task.cancel()
                }
            }
        }
    }

    /// A Mac unpaired: its pictures go, from memory and disk.
    func forget(hostId: String) {
        memory.removeAllObjects()
        guard let dir = Self.hostFolder(hostId) else { return }
        Self.disk.async { try? FileManager.default.removeItem(at: dir) }
    }

    /// Every Mac forgotten: every picture goes.
    func forgetAll() {
        memory.removeAllObjects()
        guard let dir = Self.folder else { return }
        Self.disk.async { try? FileManager.default.removeItem(at: dir) }
    }

    private static func key(_ ref: String, _ hostId: String, _ maxPixels: CGFloat, _ maxPx: UInt32?) -> String {
        "\(hostId):\(Int(maxPixels)):\(maxPx.map(String.init) ?? "-"):\(ref)"
    }

    /// The sizes thumbnails are asked for in, so tiles of about the same
    /// size share one (Android's `thumbnailPx`).
    nonisolated static let thumbnailSizes: [UInt32] = [256, 512, 1024]

    /// The size to ask the Mac for a thumbnail `pixels` across in; nil (the
    /// whole picture) past the largest, or when it isn't a thumbnail.
    nonisolated static func asked(_ pixels: CGFloat, _ thumbnail: Bool) -> UInt32? {
        guard thumbnail else { return nil }
        return thumbnailSizes.first { CGFloat($0) >= pixels }
    }

    private static func cost(_ image: UIImage) -> Int {
        guard let cg = image.cgImage else { return 1 }
        return cg.bytesPerRow * cg.height
    }

    private nonisolated static func hash(_ s: String) -> String {
        SHA256.hash(data: Data(s.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    private nonisolated static func hostFolder(_ hostId: String) -> URL? {
        folder?.appendingPathComponent(hash(hostId), isDirectory: true)
    }

    /// The whole picture keeps the name it always had; a thumbnail's names its size.
    nonisolated static func file(_ ref: String, hostId: String, maxPx: UInt32?) -> URL? {
        hostFolder(hostId)?.appendingPathComponent(hash(maxPx.map { "\(ref)@\($0)" } ?? ref))
    }

    /// Decoded straight to at most `maxPixels` on its longest side (no
    /// full-size decode first), keeping its points-per-pixel right.
    private nonisolated static func decode(_ data: Data, scale: Float, maxPixels: CGFloat) async -> UIImage? {
        await Task.detached(priority: .userInitiated) {
            let base = scale.isFinite && scale > 0 ? CGFloat(scale) : 1
            guard let image = downsample(data, maxPixels: maxPixels) else { return nil }
            // Shrunk by `factor`: each pixel covers more points.
            return UIImage(cgImage: image.image, scale: base / image.factor, orientation: .up)
                .preparingForDisplay()
        }.value
    }

    /// A cached picture: its pixels-per-point scale (4 bytes), then its
    /// bytes. Reading it marks it used, for pruning.
    private nonisolated static func read(_ file: URL?) async -> (Data, Float)? {
        guard let file else { return nil }
        return await Task.detached(priority: .userInitiated) {
            guard let data = try? Data(contentsOf: file), data.count > 4 else { return nil }
            try? FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: file.path)
            let scale = data.prefix(4).withUnsafeBytes { Float(bitPattern: $0.loadUnaligned(as: UInt32.self)) }
            return (Data(data.dropFirst(4)), scale)
        }.value
    }

    private nonisolated static func write(_ bytes: Data, scale: Float, to file: URL) {
        disk.async {
            var bits = scale.bitPattern
            var out = Data(bytes: &bits, count: 4)
            out.append(bytes)
            try? FileManager.default.createDirectory(
                at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? out.write(to: file, options: .atomic)
            prune()
        }
    }

    /// Past `diskLimit`, the least recently read pictures go.
    private nonisolated static func prune() {
        guard let folder else { return }
        let keys: [URLResourceKey] = [.fileSizeKey, .contentModificationDateKey, .isRegularFileKey]
        guard let walk = FileManager.default.enumerator(at: folder, includingPropertiesForKeys: keys) else { return }
        var files: [(url: URL, size: Int, used: Date)] = []
        for case let url as URL in walk {
            guard let values = try? url.resourceValues(forKeys: Set(keys)), values.isRegularFile == true else {
                continue
            }
            files.append((url, values.fileSize ?? 0, values.contentModificationDate ?? .distantPast))
        }
        var total = files.reduce(0) { $0 + $1.size }
        guard total > diskLimit else { return }
        for file in files.sorted(by: { $0.used < $1.used }) where total > diskLimit {
            try? FileManager.default.removeItem(at: file.url)
            total -= file.size
        }
    }
}

/// `data`'s image with its longest side at most `maxPixels`, decoded at that
/// size (and turned upright), and how much it was shrunk (1: not at all).
nonisolated func downsample(_ data: Data, maxPixels: CGFloat) -> (image: CGImage, factor: CGFloat)? {
    let options = [kCGImageSourceShouldCache: false] as CFDictionary
    guard let source = CGImageSourceCreateWithData(data as CFData, options) else { return nil }
    let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any]
    let width = (properties?[kCGImagePropertyPixelWidth] as? NSNumber)?.doubleValue ?? 0
    let height = (properties?[kCGImagePropertyPixelHeight] as? NSNumber)?.doubleValue ?? 0
    let longest = CGFloat(max(width, height))
    let target = longest > 0 ? min(longest, maxPixels) : maxPixels
    let thumbnail = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceShouldCacheImmediately: true,
        kCGImageSourceThumbnailMaxPixelSize: Int(target.rounded()),
    ] as CFDictionary
    guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, thumbnail) else { return nil }
    let factor = longest > 0 ? CGFloat(max(image.width, image.height)) / longest : 1
    return (image, factor > 0 ? factor : 1)
}

/// How many pixels a picture shown `points` wide needs on this screen.
@MainActor
func pixels(forPoints points: CGFloat) -> CGFloat {
    (points * UIScreen.main.scale).rounded(.up)
}

extension EnvironmentValues {
    /// The Mac the screen shows, for its pictures.
    @Entry var halMachine: Machine?
}

/// A picture from the Mac, loaded as it shows, decoded no larger than
/// `maxPixels`. `content` draws it once it has; until then (or if it
/// can't), `placeholder` shows.
struct HalImage<Content: View, Placeholder: View>: View {
    let ref: String
    let maxPixels: CGFloat
    /// A thumbnail: a small one asked of the Mac (`HalImages.load`).
    var thumbnail = false
    @ViewBuilder let content: (UIImage) -> Content
    @ViewBuilder let placeholder: (_ failed: Bool) -> Placeholder

    @Environment(\.halMachine) private var machine
    @State private var loaded: (ref: String, image: UIImage)?
    @State private var failed: String?

    var body: some View {
        Group {
            if let image = loaded.flatMap({ $0.ref == ref ? $0.image : nil })
                ?? machine.flatMap({
                    HalImages.shared.cached(ref, hostId: $0.hostId, maxPixels: maxPixels, thumbnail: thumbnail)
                })
            {
                content(image)
            } else {
                placeholder(failed == ref)
            }
        }
        // A new ref starts afresh; leaving the screen cancels the fetch.
        .task(id: ref) {
            guard let machine else { return }
            if let image = await HalImages.shared.load(
                ref, from: machine, maxPixels: maxPixels, thumbnail: thumbnail)
            {
                loaded = (ref, image)
            } else if !Task.isCancelled {
                failed = ref
            }
        }
    }
}

/// A square tile of a thread picture; tap to open it in the viewer.
struct HalThumbnail: View {
    let ref: String
    var size: CGFloat = 120

    @Environment(GalleryState.self) private var gallery: GalleryState?

    var body: some View {
        HalImage(ref: ref, maxPixels: pixels(forPoints: size), thumbnail: true) { image in
            Image(uiImage: image)
                .resizable()
                .scaledToFill()
        } placeholder: { failed in
            ZStack {
                HalColors.surface
                if failed {
                    Image(systemName: "photo").foregroundStyle(HalColors.textFaint)
                } else {
                    PulsingDot(size: 8, color: HalColors.textFaint).frame(width: 8, height: 8)
                }
            }
        }
        .frame(width: size, height: size)
        .clipShape(RoundedRectangle(cornerRadius: HalRadii.card))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.card).stroke(HalColors.border))
        .contentShape(Rectangle())
        .onTapGesture { gallery?.open(ref) }
        .accessibilityElement()
        .accessibilityLabel(Strings.image)
        .accessibilityAddTraits(.isButton)
        .accessibilityIdentifier("thumbnail")
    }
}

/// A row of a thread's pictures, scrolling sideways.
struct ThumbnailStrip: View {
    let images: [String]
    var size: CGFloat = 120

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                // A tile shown another ref loads that one afresh (`HalImage`).
                ForEach(Array(images.enumerated()), id: \.offset) { _, ref in
                    HalThumbnail(ref: ref, size: size)
                }
            }
        }
    }
}
