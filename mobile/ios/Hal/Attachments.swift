import Observation
import PhotosUI
import SwiftUI

/// A picked photo: uploading until it has the Mac's ref.
struct Attachment: Identifiable, Equatable {
    let id: UUID
    /// The photo library's id, to skip a photo picked twice.
    let source: String?
    let thumbnail: UIImage?
    var ref: String?
}

/// Photos picked for a message, each sent to the Mac as soon as it's picked
/// (Android's `Attachments`).
@MainActor
@Observable
final class Attachments {
    private(set) var items: [Attachment] = []
    @ObservationIgnored private let machine: Machine
    @ObservationIgnored private var uploads: [UUID: Task<Void, Never>] = [:]
    /// Hears why a photo couldn't be read or sent.
    @ObservationIgnored var onError: (String) -> Void = { _ in }

    init(machine: Machine) {
        self.machine = machine
    }

    var uploading: Bool { items.contains { $0.ref == nil } }
    var refs: [String] { items.compactMap(\.ref) }

    /// What the photo picker gave: read each, show it, and send it.
    func add(_ picked: [PhotosPickerItem]) {
        for item in picked {
            let source = item.itemIdentifier
            if let source, items.contains(where: { $0.source == source }) { continue }
            let id = UUID()
            items.append(Attachment(id: id, source: source, thumbnail: nil, ref: nil))
            uploads[id] = Task { [weak self] in
                guard let self else { return }
                defer { uploads[id] = nil }
                do {
                    guard let data = try await item.loadTransferable(type: Data.self) else {
                        throw PhotoError.unreadable
                    }
                    try Task.checkCancellation()
                    // Decoded straight to the sizes needed, never at full size.
                    let thumbnail = await Task.detached(priority: .userInitiated) {
                        downsample(data, maxPixels: 252).map { UIImage(cgImage: $0.image) }
                    }.value
                    if let at = items.firstIndex(where: { $0.id == id }) { items[at] = Attachment(id: id, source: source, thumbnail: thumbnail, ref: nil) }
                    let ref = try await machine.uploadPhoto(data)
                    try Task.checkCancellation()
                    if let at = items.firstIndex(where: { $0.id == id }) { items[at].ref = ref }
                } catch {
                    // Removed while it went: nothing to say.
                    guard !Task.isCancelled, items.contains(where: { $0.id == id }) else { return }
                    items.removeAll { $0.id == id }
                    onError(clientMessage(error))
                }
            }
        }
    }

    func remove(_ attachment: Attachment) {
        uploads.removeValue(forKey: attachment.id)?.cancel()
        items.removeAll { $0.id == attachment.id }
    }

    /// The photos, gone from here (to send with a message).
    func take() -> [Attachment] {
        defer { items = [] }
        return items
    }
}

/// Thumbnails of the picked photos, each with a remove button.
struct AttachmentRow: View {
    let attachments: Attachments

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(attachments.items) { attachment in
                    ZStack(alignment: .topTrailing) {
                        Group {
                            if let thumbnail = attachment.thumbnail {
                                Image(uiImage: thumbnail).resizable().scaledToFill()
                            } else {
                                HalColors.surface
                            }
                        }
                        .frame(width: 84, height: 84)
                        .clipShape(RoundedRectangle(cornerRadius: HalRadii.card))
                        .overlay(RoundedRectangle(cornerRadius: HalRadii.card).stroke(HalColors.border))
                        .overlay {
                            if attachment.ref == nil { PulsingDot(size: 11, color: HalColors.textFaint).frame(width: 11, height: 11) }
                        }
                        Button {
                            Haptics.click()
                            attachments.remove(attachment)
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 11, weight: .bold))
                                .foregroundStyle(HalColors.text)
                                .frame(width: 24, height: 24)
                                .background(HalColors.menuBg.opacity(0.9), in: Circle())
                                .padding(4)
                                .frame(width: 44, height: 44, alignment: .topTrailing)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Strings.removePhoto)
                    }
                }
            }
        }
    }
}
