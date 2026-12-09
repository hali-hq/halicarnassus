import SwiftUI

/// What an agent showed the user with `hal call preview show`, as the Mac's
/// transcript card draws it (`plugins/conversation/src/preview_card.rs`): a
/// heading, then the pictures, each with its caption under it. Tapping one
/// opens the call's pictures full screen at it; the heading opens them where
/// the call started. On its own row, never folded into a tool group.
struct PreviewCard: View {
    let card: PreviewCardView

    @Environment(GalleryState.self) private var gallery: GalleryState?
    @Environment(\.dynamicTypeSize) private var typeSize

    /// Two to a row, filling a phone's width (a little over the Mac's 160);
    /// one picture is half a row.
    private let columns = [GridItem(.adaptive(minimum: 130, maximum: 200), spacing: 8, alignment: .top)]
    /// The icon grows with the text, half as fast.
    @ScaledMetric(relativeTo: .subheadline) private var scaledIcon: CGFloat = 14
    private var iconSize: CGFloat { 14 + (scaledIcon - 14) / 2 }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                Haptics.click()
                gallery?.open(card.galleryPictures, at: Int(card.start))
            } label: {
                // The icon on the first line; "Preview" muted, the dot faint, the
                // title in full, as the Mac's card and a tool group's header read.
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Image(systemName: "photo.on.rectangle")
                        .font(.system(size: iconSize))
                        .foregroundStyle(HalColors.textMuted)
                        .frame(width: max(17, iconSize + 3))
                    (Text(Strings.previewCardLabel).foregroundColor(HalColors.textMuted)
                        + Text(" · ").foregroundColor(HalColors.textFaint)
                        + Text(card.about).foregroundColor(HalColors.text))
                        .font(.subheadline.weight(.semibold))
                        .lineLimit(typeSize.isAccessibilitySize ? 4 : 2)
                        .multilineTextAlignment(.leading)
                    Spacer(minLength: 0)
                }
                .frame(minHeight: 44)
                .padding(.horizontal, 4)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityAddTraits(.isHeader)
            .accessibilityHint(Strings.viewPictures)
            .accessibilityIdentifier("preview.heading")
            LazyVGrid(columns: columns, alignment: .leading, spacing: 10) {
                ForEach(Array(card.pictures.enumerated()), id: \.offset) { index, picture in
                    CaptionedThumbnail(picture: picture) {
                        Haptics.click()
                        gallery?.open(card.galleryPictures, at: index)
                    }
                }
            }
            .padding(.horizontal, 4)
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("transcript.preview")
    }
}

/// A thumbnail with its caption under it, the thumbnail's width, at most two lines.
private struct CaptionedThumbnail: View {
    let picture: PictureView
    let onTap: () -> Void

    var body: some View {
        Button(action: onTap) {
            VStack(alignment: .leading, spacing: 4) {
                Color.clear
                    .aspectRatio(16 / 11, contentMode: .fit)
                    .overlay {
                        HalImage(ref: picture.image, maxPixels: pixels(forPoints: 160), thumbnail: true) { image in
                            Image(uiImage: image).resizable().scaledToFill()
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
                    }
                    .clipShape(RoundedRectangle(cornerRadius: HalRadii.card))
                    .overlay(RoundedRectangle(cornerRadius: HalRadii.card).stroke(HalColors.border))
                if let caption = picture.caption {
                    Text(caption)
                        .font(.footnote)
                        .foregroundStyle(HalColors.textMuted)
                        .lineLimit(2)
                        .multilineTextAlignment(.leading)
                        .padding(.horizontal, 2)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        // One button, read as its caption, else "Image".
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(picture.caption ?? Strings.image)
        .accessibilityAddTraits(.isButton)
        .accessibilityIdentifier("preview.thumbnail")
    }
}
