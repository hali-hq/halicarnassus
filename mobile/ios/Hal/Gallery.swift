import Observation
import SwiftUI

/// Where a thread's pictures open: one full-screen viewer that pages through
/// them all (Android's `GalleryState`). `images` lists the thread's pictures
/// now; it's read only when the viewer opens.
@MainActor
@Observable
final class GalleryState {
    /// What the viewer pages through while open: the pictures as they were when it opened.
    private(set) var shown: [String] = []
    /// The page on screen.
    var page = 0
    var isOpen = false
    @ObservationIgnored private let images: () -> [String]

    init(images: @escaping () -> [String]) {
        self.images = images
    }

    /// A tapped markdown link in a conversation: a picture on the Mac opens
    /// here, a web page through `web` (the Mac's plugin panel for it, else
    /// the browser); nothing else leaves the app.
    func openLink(_ url: URL, web: (URL) -> Void) -> OpenURLAction.Result {
        if let ref = MarkdownLink.imageRef(url) {
            open(ref)
            return .handled
        }
        guard MarkdownLink.web(url.absoluteString) != nil else { return .discarded }
        web(url)
        return .handled
    }

    /// Open the viewer at `ref`, among the thread's pictures (or alone, if it isn't one).
    func open(_ ref: String) {
        let list = images()
        if let at = list.firstIndex(of: ref) {
            shown = list
            page = at
        } else {
            shown = [ref]
            page = 0
        }
        isOpen = true
    }
}

/// Pictures full screen: swipe between them, pinch or double-tap to zoom
/// (and drag about while zoomed: paging stops until it's back to fitted),
/// tap to hide or show the page count and Close.
struct ImageViewer: View {
    let gallery: GalleryState
    @State private var chrome = true
    @State private var page: Int?
    /// The page on screen is zoomed: drags pan it, not the pager.
    @State private var zoomed = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let images = gallery.shown
        ZStack(alignment: .top) {
            Color.black.ignoresSafeArea()
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(spacing: 0) {
                    ForEach(Array(images.enumerated()), id: \.offset) { index, ref in
                        ZoomablePage(
                            ref: ref, current: index == (page ?? gallery.page),
                            onZoomed: { zoomed = $0 }, onTap: { chrome.toggle() }
                        )
                        .containerRelativeFrame([.horizontal, .vertical])
                        .id(index)
                    }
                }
                .scrollTargetLayout()
            }
            .scrollTargetBehavior(.paging)
            .scrollPosition(id: $page)
            .scrollDisabled(zoomed)
            .ignoresSafeArea()
            .onAppear { page = gallery.page }
            .onChange(of: page) { _, now in if let now { gallery.page = now } }
            if chrome {
                ZStack {
                    if images.count > 1 {
                        Text(Strings.imagePage((page ?? gallery.page) + 1, images.count))
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                            .background(.black.opacity(0.55), in: Capsule())
                            .accessibilityIdentifier("gallery.page")
                    }
                    HStack {
                        Spacer()
                        Button {
                            Haptics.click()
                            dismiss()
                        } label: {
                            Image(systemName: "xmark")
                                .font(.body.weight(.semibold))
                                .foregroundStyle(.white)
                                .frame(width: 44, height: 44)
                                .background(.black.opacity(0.55), in: Circle())
                        }
                        .accessibilityLabel(Strings.close)
                        .accessibilityIdentifier("gallery.close")
                    }
                }
                .padding(8)
            }
        }
        .statusBarHidden(!chrome)
    }
}

/// One picture, fitted, that zooms about the fingers (or the double-tapped
/// point), and pans while zoomed. Scrolled away, it's back to fitted.
private struct ZoomablePage: View {
    let ref: String
    let current: Bool
    let onZoomed: (Bool) -> Void
    let onTap: () -> Void

    private static let maxZoom: CGFloat = 6
    private static let doubleTapZoom: CGFloat = 2.5

    @State private var scale: CGFloat = 1
    @State private var offset: CGSize = .zero
    /// Where a pinch or drag started from.
    @State private var start: (scale: CGFloat, offset: CGSize)?

    var body: some View {
        GeometryReader { geometry in
            let size = geometry.size
            HalImage(ref: ref, maxPixels: pixels(forPoints: max(size.width, size.height) * 2)) { image in
                Image(uiImage: image)
                    .resizable()
                    .scaledToFit()
                    .frame(width: size.width, height: size.height)
                    .scaleEffect(scale)
                    .offset(offset)
                    .accessibilityLabel(Strings.image)
                    .accessibilityIdentifier("gallery.image")
            } placeholder: { failed in
                VStack(spacing: 8) {
                    if failed {
                        Image(systemName: "photo.badge.exclamationmark")
                            .font(.system(size: 40))
                            .foregroundStyle(.white.opacity(0.6))
                        Text(Strings.imageFailed)
                            .foregroundStyle(.white.opacity(0.7))
                    } else {
                        PulsingDot(size: 10, color: .white.opacity(0.6), label: Strings.loading).frame(width: 10, height: 10)
                    }
                }
                .frame(width: size.width, height: size.height)
            }
            .contentShape(Rectangle())
            .gesture(
                MagnifyGesture()
                    .onChanged { value in
                        let from = start ?? (scale, offset)
                        start = from
                        let next = min(max(from.scale * value.magnification, 1), Self.maxZoom)
                        // The point under the fingers stays under them.
                        let pivot = CGSize(
                            width: value.startLocation.x - size.width / 2,
                            height: value.startLocation.y - size.height / 2)
                        let ratio = next / from.scale
                        set(
                            next,
                            CGSize(
                                width: (from.offset.width - pivot.width) * ratio + pivot.width,
                                height: (from.offset.height - pivot.height) * ratio + pivot.height),
                            in: size)
                    }
                    .onEnded { _ in start = nil }
            )
            // Pans only while zoomed: otherwise the pager has the drag.
            .simultaneousGesture(
                DragGesture(minimumDistance: 10)
                    .onChanged { value in
                        guard scale > 1 else { return }
                        let from = start ?? (scale, offset)
                        start = from
                        set(scale, from.offset + value.translation, in: size)
                    }
                    .onEnded { _ in start = nil },
                including: scale > 1 ? .all : .subviews
            )
            .onTapGesture(count: 2) { at in
                withAnimation(.easeOut(duration: 0.2)) {
                    if scale > 1 {
                        set(1, .zero, in: size)
                    } else {
                        let z = Self.doubleTapZoom
                        set(
                            z,
                            CGSize(width: (size.width / 2 - at.x) * (z - 1), height: (size.height / 2 - at.y) * (z - 1)),
                            in: size)
                    }
                }
            }
            .onTapGesture(perform: onTap)
        }
        .onChange(of: current) { _, now in
            if now {
                onZoomed(scale > 1)
            } else {
                scale = 1
                offset = .zero
            }
        }
    }

    private func set(_ next: CGFloat, _ o: CGSize, in size: CGSize) {
        scale = next
        let maxX = size.width * max(next - 1, 0) / 2
        let maxY = size.height * max(next - 1, 0) / 2
        offset = CGSize(width: min(max(o.width, -maxX), maxX), height: min(max(o.height, -maxY), maxY))
        if current { onZoomed(next > 1) }
    }
}

private func + (a: CGSize, b: CGSize) -> CGSize { CGSize(width: a.width + b.width, height: a.height + b.height) }
