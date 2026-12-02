import AVFoundation
import SwiftUI
import VisionKit

/// The text of a pairing code, scanned or pasted, as a pairing: nil when it
/// isn't one. The core reads it (`parsePairingLink`); a QR code's payload may
/// come with a trailing newline, pasted text with spaces.
func pairingInfo(fromText text: String) -> PairingInfo? {
    #if DEBUG
        // Debug builds also take a test host on loopback or off the tailnet.
        let anyHost = true
    #else
        let anyHost = false
    #endif
    return parsePairingLink(text: text.trimmingCharacters(in: .whitespacesAndNewlines), anyHost: anyHost)
}

/// Scanning the Mac's pairing QR code with the camera (VisionKit's data
/// scanner). The Simulator has no camera.
enum QRScanner {
    /// Whether to offer scanning: the device can, and the camera isn't
    /// barred by Screen Time or a profile. Not `isAvailable`, which is false
    /// until the camera is allowed, and only scanning asks for that. Denied
    /// still offers it: tapping says where to allow it.
    @MainActor static var offered: Bool {
        DataScannerViewController.isSupported && AVCaptureDevice.authorizationStatus(for: .video) != .restricted
    }

    /// Ask for the camera the first time; nil when it can scan now, else
    /// why not.
    @MainActor static func prepare() async -> String? {
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .notDetermined:
            guard await AVCaptureDevice.requestAccess(for: .video) else { return Strings.cameraDenied }
        case .denied, .restricted:
            return Strings.cameraDenied
        default:
            break
        }
        return DataScannerViewController.isAvailable ? nil : Strings.cameraUnavailable
    }
}

/// The camera full screen until it sees a QR code: `onScanned` gets its
/// text, `onFailed` why the camera couldn't scan.
struct QRScannerScreen: View {
    let onScanned: (String) -> Void
    let onFailed: (String) -> Void
    let onCancel: () -> Void

    var body: some View {
        ZStack(alignment: .bottom) {
            DataScannerView(onScanned: onScanned, onFailed: onFailed).ignoresSafeArea()
            Text(Strings.scanHint)
                .font(.callout.weight(.medium))
                .foregroundStyle(.white)
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
                .background(.black.opacity(0.55), in: Capsule())
                .padding(.bottom, 40)
        }
        .overlay(alignment: .topLeading) {
            Button(action: onCancel) {
                Image(systemName: "xmark")
                    .font(.system(size: 17, weight: .semibold))
                    .foregroundStyle(.white)
                    .frame(width: 44, height: 44)
                    .background(.black.opacity(0.45), in: Circle())
            }
            .accessibilityLabel(Strings.cancel)
            .padding(16)
        }
    }
}

private struct DataScannerView: UIViewControllerRepresentable {
    let onScanned: (String) -> Void
    let onFailed: (String) -> Void

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])], qualityLevel: .balanced,
            recognizesMultipleItems: false, isHighFrameRateTrackingEnabled: false, isPinchToZoomEnabled: true,
            isGuidanceEnabled: true, isHighlightingEnabled: true)
        scanner.delegate = context.coordinator
        return scanner
    }

    func updateUIViewController(_ scanner: DataScannerViewController, context: Context) {
        let coordinator = context.coordinator
        coordinator.onScanned = onScanned
        coordinator.onFailed = onFailed
        // Once: an update while the screen goes (after a code was read)
        // mustn't start the camera again. After this update, not during it:
        // the scanner is in its window by then, and a failure changes the
        // pairing screen's state, which a view update mustn't.
        guard !coordinator.started else { return }
        coordinator.started = true
        Task { @MainActor [weak scanner] in
            guard let scanner, !coordinator.finished else { return }
            do {
                try scanner.startScanning()
            } catch {
                coordinator.fail(error)
            }
        }
    }

    static func dismantleUIViewController(_ scanner: DataScannerViewController, coordinator: Coordinator) {
        scanner.stopScanning()
    }

    func makeCoordinator() -> Coordinator { Coordinator(onScanned: onScanned, onFailed: onFailed) }

    @MainActor
    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        var onScanned: (String) -> Void
        var onFailed: (String) -> Void
        /// The camera was started (once only).
        var started = false
        /// A code was read, or scanning failed: nothing more is reported.
        private var done = false
        var finished: Bool { done }

        init(onScanned: @escaping (String) -> Void, onFailed: @escaping (String) -> Void) {
            self.onScanned = onScanned
            self.onFailed = onFailed
        }

        func fail(_ error: Error) {
            guard !done else { return }
            done = true
            onFailed(error.localizedDescription)
        }

        func dataScanner(_ dataScanner: DataScannerViewController, becameUnavailableWithError error: DataScannerViewController.ScanningUnavailable) {
            fail(error)
        }

        func dataScanner(
            _ dataScanner: DataScannerViewController, didAdd addedItems: [RecognizedItem],
            allItems: [RecognizedItem]
        ) {
            guard !done else { return }
            for item in addedItems {
                if case .barcode(let code) = item, let text = code.payloadStringValue {
                    done = true
                    dataScanner.stopScanning()
                    onScanned(text)
                    return
                }
            }
        }
    }
}
