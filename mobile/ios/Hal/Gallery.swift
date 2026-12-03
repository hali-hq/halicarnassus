import Observation
import SwiftUI

/// A picture the viewer pages through, with what the agent said it shows
/// (`hal call preview show --caption`) and the set it was shown in (`--title`).
struct GalleryPicture: Equatable {
    let ref: String
    var caption: String?
    var title: String?
}

/// Where a thread's pictures open: one full-screen viewer that pages through
/// them all (Android's `GalleryState`). `images` lists the thread's pictures
/// now; it's read only when the viewer opens.
@MainActor
@Observable
final class GalleryState {
    /// What the viewer pages through while open: the pictures as they were when it opened.
    private(set) var shown: [GalleryPicture] = []
    /// The page on screen.
    var page = 0
    var isOpen = false
    @ObservationIgnored private let images: () -> [GalleryPicture]

    init(images: @escaping () -> [GalleryPicture]) {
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
        if let at = list.firstIndex(where: { $0.ref == ref }) {
            shown = list
            page = at
        } else {
            shown = [GalleryPicture(ref: ref)]
            page = 0
        }
        isOpen = true
    }

    /// Open the viewer on just `set` (one preview call's pictures), at `at`.
    func open(_ set: [GalleryPicture], at: Int) {
        guard !set.isEmpty else { return }
        shown = set
        page = min(max(at, 0), set.count - 1)
        isOpen = true
    }
}

/// How dark the viewer's bands are: enough for white text over a light picture.
private let scrimOpacity = 0.75
/// The most of the screen's height a caption takes before it scrolls.
private let captionMaxHeight = 0.28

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
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.verticalSizeClass) private var verticalSize

    var body: some View {
        let images = gallery.shown
        ZStack(alignment: .top) {
            Color.black.ignoresSafeArea()
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(spacing: 0) {
                    ForEach(Array(images.enumerated()), id: \.offset) { index, picture in
                        ZoomablePage(
                            picture: picture, current: index == (page ?? gallery.page), captionShown: chrome,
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
                let current = min(max(page ?? gallery.page, 0), max(images.count - 1, 0))
                let picture = images.indices.contains(current) ? images[current] : nil
                // Large text, or a phone on its side: the title keeps to one line.
                let titleLines = typeSize.isAccessibilitySize || verticalSize == .compact ? 1 : 2
                ZStack(alignment: .top) {
                    // The set's title above the page count, clear of Close on either side.
                    if picture?.title != nil || images.count > 1 {
                        VStack(spacing: 2) {
                            if let title = picture?.title {
                                Text(title)
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(.white)
                                    .multilineTextAlignment(.center)
                                    .lineLimit(titleLines)
                                    .accessibilityAddTraits(.isHeader)
                                    .accessibilityIdentifier("gallery.title")
                            }
                            if images.count > 1 {
                                Text(Strings.imagePage(current + 1, images.count))
                                    .font(.subheadline.weight(.medium))
                                    .foregroundStyle(.white.opacity(picture?.title == nil ? 1 : 0.8))
                                    .accessibilityIdentifier("gallery.page")
                            }
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 6)
                        .background(.black.opacity(scrimOpacity), in: RoundedRectangle(cornerRadius: HalRadii.card))
                        .padding(.horizontal, 56)
                    }
                    HStack {
                        Spacer()
                        Button {
                            Haptics.click()
                            dismiss()
                        } label: {
                            // A fixed glyph: the button stays 44 points at any text size.
                            Image(systemName: "xmark")
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundStyle(.white)
                                .frame(width: 44, height: 44)
                                .background(.black.opacity(scrimOpacity), in: Circle())
                        }
                        .accessibilityLabel(Strings.close)
                        .accessibilityIdentifier("gallery.close")
                    }
                }
                .padding(8)
                // What the picture shows, under it: the agent's caption, when it
                // gave one. A long one scrolls rather than covering the picture.
                if let caption = picture?.caption {
                    GeometryReader { geometry in
                        VStack {
                            Spacer()
                            // Short, it's as tall as its lines; long, it scrolls in the cap.
                            ViewThatFits(in: .vertical) {
                                captionText(caption)
                                ScrollView { captionText(caption) }
                            }
                            .frame(maxHeight: geometry.size.height * captionMaxHeight)
                            .background(.black.opacity(scrimOpacity), in: RoundedRectangle(cornerRadius: HalRadii.card))
                            .frame(maxWidth: 600)
                            .padding(.horizontal, 16)
                            .padding(.bottom, 12)
                            .accessibilityElement(children: .combine)
                            .accessibilityIdentifier("gallery.caption")
                            // A new view per picture: the next caption starts at its top.
                            .id(picture?.ref)
                        }
                        .frame(maxWidth: .infinity)
                    }
                }
            }
        }
        .statusBarHidden(!chrome)
    }

    private func captionText(_ caption: String) -> some View {
        Text(caption)
            .font(.subheadline)
            .foregroundStyle(.white)
            .multilineTextAlignment(.center)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
    }
}

/// One picture, fitted, that zooms about the fingers (or the double-tapped
/// point), and pans while zoomed. Scrolled away, it's back to fitted.
private struct ZoomablePage: View {
    let picture: GalleryPicture
    private var ref: String { picture.ref }
    let current: Bool
    /// The viewer's caption band is on screen: the picture leaves the caption to it.
    let captionShown: Bool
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
                    .accessibilityLabel(captionShown ? Strings.image : picture.caption ?? Strings.image)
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
