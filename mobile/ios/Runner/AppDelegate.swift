import Flutter
import ImageIO
import Network
import Photos
import PhotosUI
import Security
import UIKit
import UniformTypeIdentifiers

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate, PHPickerViewControllerDelegate {
  private var channel: FlutterMethodChannel?
  private var browser: NWBrowser?
  private var discoveredEndpoints: [String: NWEndpoint] = [:]
  private var pendingPickResult: FlutterResult?

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  func didInitializeImplicitFlutterEngine(_ engineBridge: FlutterImplicitEngineBridge) {
    GeneratedPluginRegistrant.register(with: engineBridge.pluginRegistry)
    let ch = FlutterMethodChannel(
      name: "latent/platform",
      binaryMessenger: engineBridge.applicationRegistrar.messenger()
    )
    self.channel = ch
    ch.setMethodCallHandler { [weak self] call, result in
      self?.handleMethod(call, result: result)
    }
  }

  private func handleMethod(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "deviceInfo":
      let supportDir = (try? FileManager.default.url(
        for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true
      ).appendingPathComponent("Latent", isDirectory: true))
      let cacheDir = (try? FileManager.default.url(
        for: .cachesDirectory, in: .userDomainMask, appropriateFor: nil, create: true
      ).appendingPathComponent("LatentThumbs", isDirectory: true))
      if let s = supportDir { try? FileManager.default.createDirectory(at: s, withIntermediateDirectories: true) }
      if let c = cacheDir { try? FileManager.default.createDirectory(at: c, withIntermediateDirectories: true) }
      let p3 = UITraitCollection.current.displayGamut == .P3
      result([
        "deviceName": UIDevice.current.name,
        "dataDir": supportDir?.path ?? "",
        "cacheDir": cacheDir?.path ?? "",
        "supportsP3": p3,
        "launchArgs": ProcessInfo.processInfo.arguments,
      ])

    case "loadIdentity":
      result(loadKeychainIdentity())

    case "saveIdentity":
      guard let args = call.arguments as? [String: Any], let hex = args["hex"] as? String else {
        result(FlutterError(code: "bad_args", message: "missing hex", details: nil))
        return
      }
      saveKeychainIdentity(hex)
      result(nil)

    case "bonjourStart":
      startBonjour()
      result(nil)

    case "bonjourStop":
      stopBonjour()
      result(nil)

    case "bonjourResolve":
      guard let args = call.arguments as? [String: Any], let name = args["name"] as? String,
            let endpoint = discoveredEndpoints[name] else {
        result(FlutterError(code: "not_found", message: "Mac not currently discovered on Bonjour", details: nil))
        return
      }
      resolveEndpoint(endpoint, completion: result)

    case "encodeJpeg":
      guard let args = call.arguments as? [String: Any],
            let typed = args["rgba"] as? FlutterStandardTypedData,
            let width = args["width"] as? Int,
            let height = args["height"] as? Int,
            let space = args["colorSpace"] as? Int,
            let quality = args["quality"] as? Double,
            let fileName = args["fileName"] as? String,
            let note = args["note"] as? String else {
        result(FlutterError(code: "bad_args", message: "missing encodeJpeg arguments", details: nil))
        return
      }
      DispatchQueue.global(qos: .userInitiated).async {
        do {
          let out = try self.encodeJpeg(
            rgba: typed.data, width: width, height: height, colorSpace: space,
            quality: quality, fileName: fileName, note: note
          )
          DispatchQueue.main.async { result(out) }
        } catch {
          DispatchQueue.main.async {
            result(FlutterError(code: "export", message: error.localizedDescription, details: nil))
          }
        }
      }

    case "shareFile":
      guard let args = call.arguments as? [String: Any], let path = args["path"] as? String else {
        result(FlutterError(code: "bad_args", message: "missing path", details: nil))
        return
      }
      let url = URL(fileURLWithPath: path)
      DispatchQueue.main.async {
        guard let vc = self.topViewController() else {
          result(FlutterError(code: "ui", message: "no active view controller", details: nil))
          return
        }
        let activity = UIActivityViewController(activityItems: [url], applicationActivities: nil)
        if let pop = activity.popoverPresentationController {
          pop.sourceView = vc.view
          pop.sourceRect = CGRect(x: vc.view.bounds.midX, y: vc.view.bounds.maxY - 60, width: 1, height: 1)
        }
        vc.present(activity, animated: true)
        result(nil)
      }

    case "saveToPhotos":
      guard let args = call.arguments as? [String: Any], let path = args["path"] as? String else {
        result(FlutterError(code: "bad_args", message: "missing path", details: nil))
        return
      }
      let url = URL(fileURLWithPath: path)
      PHPhotoLibrary.requestAuthorization(for: .addOnly) { status in
        guard status == .authorized || status == .limited else {
          DispatchQueue.main.async {
            result(FlutterError(code: "denied", message: "Photos access denied. Enable Add Photos in Settings.", details: nil))
          }
          return
        }
        PHPhotoLibrary.shared().performChanges({
          PHAssetChangeRequest.creationRequestForAssetFromImage(atFileURL: url)
        }) { ok, err in
          DispatchQueue.main.async {
            if ok {
              result(nil)
            } else {
              result(FlutterError(code: "photos", message: err?.localizedDescription ?? "could not save to Photos", details: nil))
            }
          }
        }
      }

    case "pickLocalPhotos":
      presentPhotoPicker(result: result)

    default:
      result(FlutterMethodNotImplemented)
    }
  }

  // MARK: - On-device photo picker (PHPickerViewController)

  private func presentPhotoPicker(result: @escaping FlutterResult) {
    DispatchQueue.main.async {
      guard let vc = self.topViewController() else {
        result(FlutterError(code: "ui", message: "no active view controller", details: nil))
        return
      }
      if self.pendingPickResult != nil {
        result(FlutterError(code: "busy", message: "photo picker already open", details: nil))
        return
      }
      self.pendingPickResult = result
      var config = PHPickerConfiguration(photoLibrary: .shared())
      config.filter = .images
      config.selectionLimit = 20
      config.preferredAssetRepresentationMode = .current
      let picker = PHPickerViewController(configuration: config)
      picker.delegate = self
      vc.present(picker, animated: true)
    }
  }

  func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
    picker.dismiss(animated: true)
    guard let callback = pendingPickResult else { return }
    pendingPickResult = nil
    if results.isEmpty {
      callback([])
      return
    }
    let group = DispatchGroup()
    let lock = NSLock()
    var imported: [[String: Any]] = []

    for (idx, item) in results.enumerated() {
      let provider = item.itemProvider
      guard provider.hasItemConformingToTypeIdentifier(UTType.image.identifier) else { continue }
      group.enter()
      provider.loadFileRepresentation(forTypeIdentifier: UTType.image.identifier) { url, _ in
        defer { group.leave() }
        guard let srcURL = url else { return }
        // Copy synchronously before the temporary file URL is cleaned up after this closure.
        let tmpCopy = FileManager.default.temporaryDirectory
          .appendingPathComponent("latent_src_\(UUID().uuidString)_\(srcURL.lastPathComponent)")
        do {
          try FileManager.default.copyItem(at: srcURL, to: tmpCopy)
        } catch {
          return
        }
        defer { try? FileManager.default.removeItem(at: tmpCopy) }
        let fallbackName = provider.suggestedName.map { "\($0).jpg" } ?? "IMG_\(idx + 1).jpg"
        let fileName = srcURL.lastPathComponent.isEmpty ? fallbackName : srcURL.lastPathComponent
        if let decoded = self.decodeImageForImport(url: tmpCopy, fileName: fileName) {
          lock.lock()
          imported.append(decoded)
          lock.unlock()
        }
      }
    }

    group.notify(queue: .main) {
      callback(imported)
    }
  }

  private func decodeImageForImport(url: URL, fileName: String) -> [String: Any]? {
    guard let src = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
    let props = (CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any]) ?? [:]
    let rawW = (props[kCGImagePropertyPixelWidth] as? Int) ?? 0
    let rawH = (props[kCGImagePropertyPixelHeight] as? Int) ?? 0
    let orientation = (props[kCGImagePropertyOrientation] as? Int) ?? 1
    let swapped = orientation >= 5 && orientation <= 8
    let sourceW = swapped ? rawH : rawW
    let sourceH = swapped ? rawW : rawH

    let thumbOpts: [CFString: Any] = [
      kCGImageSourceCreateThumbnailFromImageAlways: true,
      kCGImageSourceCreateThumbnailWithTransform: true,
      kCGImageSourceThumbnailMaxPixelSize: 2048,
      kCGImageSourceShouldCacheImmediately: true,
    ]
    guard let cg = CGImageSourceCreateThumbnailAtIndex(src, 0, thumbOpts as CFDictionary)
      ?? CGImageSourceCreateImageAtIndex(src, 0, nil) else { return nil }

    let w = cg.width
    let h = cg.height
    guard w > 0, h > 0 else { return nil }

    let isWide = cg.colorSpace?.isWideGamutRGB ?? false
    let colorSpaceCode = isWide ? 1 : 0
    let targetSpace = CGColorSpace(name: isWide ? CGColorSpace.displayP3 : CGColorSpace.sRGB)
      ?? CGColorSpaceCreateDeviceRGB()

    var rgba = Data(count: w * h * 4)
    let ok: Bool = rgba.withUnsafeMutableBytes { buf in
      guard let base = buf.baseAddress,
            let ctx = CGContext(
              data: base, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
              space: targetSpace,
              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue | CGBitmapInfo.byteOrder32Big.rawValue
            ) else { return false }
      ctx.draw(cg, in: CGRect(x: 0, y: 0, width: w, height: h))
      return true
    }
    guard ok else { return nil }

    let rgbaURL = FileManager.default.temporaryDirectory
      .appendingPathComponent("latent_rgba_\(UUID().uuidString).rgba")
    do {
      try rgba.write(to: rgbaURL)
    } catch {
      return nil
    }

    let tiff = (props[kCGImagePropertyTIFFDictionary] as? [CFString: Any]) ?? [:]
    let exif = (props[kCGImagePropertyExifDictionary] as? [CFString: Any]) ?? [:]
    let make = (tiff[kCGImagePropertyTIFFMake] as? String)?.trimmingCharacters(in: .whitespaces) ?? ""
    let model = (tiff[kCGImagePropertyTIFFModel] as? String)?.trimmingCharacters(in: .whitespaces) ?? ""
    let camera: String
    if !make.isEmpty && !model.isEmpty {
      camera = model.lowercased().hasPrefix(make.lowercased()) ? model : "\(make) \(model)"
    } else if !model.isEmpty {
      camera = model
    } else if !make.isEmpty {
      camera = make
    } else {
      camera = UIDevice.current.name
    }
    let lens = (exif[kCGImagePropertyExifLensModel] as? String) ?? ""
    let isoList = exif[kCGImagePropertyExifISOSpeedRatings] as? [NSNumber]
    let iso = isoList?.first?.doubleValue ?? 0.0
    let shutter = (exif[kCGImagePropertyExifExposureTime] as? NSNumber)?.doubleValue ?? 0.0
    let aperture = (exif[kCGImagePropertyExifFNumber] as? NSNumber)?.doubleValue ?? 0.0
    let focal = (exif[kCGImagePropertyExifFocalLength] as? NSNumber)?.doubleValue ?? 0.0

    var captureUnix: Int64? = nil
    if let dtStr = (exif[kCGImagePropertyExifDateTimeOriginal] as? String)
      ?? (tiff[kCGImagePropertyTIFFDateTime] as? String) {
      let fmt = DateFormatter()
      fmt.locale = Locale(identifier: "en_US_POSIX")
      fmt.dateFormat = "yyyy:MM:dd HH:mm:ss"
      if let d = fmt.date(from: dtStr) {
        captureUnix = Int64(d.timeIntervalSince1970)
      }
    }

    var meta: [String: Any] = [
      "source_width": sourceW > 0 ? sourceW : w,
      "source_height": sourceH > 0 ? sourceH : h,
      "camera": camera,
      "lens": lens,
      "iso": iso,
      "shutter_seconds": shutter,
      "aperture": aperture,
      "focal_length_mm": focal,
    ]
    if let ts = captureUnix { meta["capture_time_unix"] = ts }

    return [
      "fileName": fileName,
      "rgbaPath": rgbaURL.path,
      "width": w,
      "height": h,
      "colorSpace": colorSpaceCode,
      "meta": meta,
    ]
  }

  private func topViewController() -> UIViewController? {
    let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
    let root = scenes.flatMap { $0.windows }.first(where: { $0.isKeyWindow })?.rootViewController
    var vc = root
    while let presented = vc?.presentedViewController { vc = presented }
    return vc
  }

  // MARK: - Keychain (compatible with SwiftUI 0.1 identity)

  private let kcService = "app.latent.mobile.sync-identity"
  private let kcAccount = "device"

  private func loadKeychainIdentity() -> String? {
    let q: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: kcService,
      kSecAttrAccount as String: kcAccount,
      kSecReturnData as String: true,
      kSecMatchLimit as String: kSecMatchLimitOne,
    ]
    var out: AnyObject?
    guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let data = out as? Data else { return nil }
    return String(data: data, encoding: .utf8)
  }

  private func saveKeychainIdentity(_ hex: String) {
    let base: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: kcService,
      kSecAttrAccount as String: kcAccount,
    ]
    SecItemDelete(base as CFDictionary)
    var add = base
    add[kSecValueData as String] = Data(hex.utf8)
    add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    SecItemAdd(add as CFDictionary, nil)
  }

  // MARK: - Bonjour

  private func startBonjour() {
    guard browser == nil else { return }
    let b = NWBrowser(for: .bonjour(type: "_latent-sync._tcp", domain: nil), using: .tcp)
    b.browseResultsChangedHandler = { [weak self] results, _ in
      var map: [String: NWEndpoint] = [:]
      for r in results {
        if case let .service(name, _, _, _) = r.endpoint {
          map[name] = r.endpoint
        }
      }
      let names = map.keys.sorted()
      DispatchQueue.main.async {
        self?.discoveredEndpoints = map
        self?.channel?.invokeMethod("onDiscoveredMacs", arguments: names)
      }
    }
    b.start(queue: .global(qos: .userInitiated))
    browser = b
  }

  private func stopBonjour() {
    browser?.cancel()
    browser = nil
    discoveredEndpoints.removeAll()
  }

  private func resolveEndpoint(_ endpoint: NWEndpoint, completion: @escaping FlutterResult) {
    let params = NWParameters.tcp
    if let ip = params.defaultProtocolStack.internetProtocol as? NWProtocolIP.Options { ip.version = .v4 }
    let conn = NWConnection(to: endpoint, using: params)
    var done = false
    let finish: (Any?) -> Void = { value in
      guard !done else { return }
      done = true
      conn.cancel()
      DispatchQueue.main.async { completion(value) }
    }
    conn.stateUpdateHandler = { state in
      switch state {
      case .ready:
        if case let .hostPort(host, port)? = conn.currentPath?.remoteEndpoint {
          var h = "\(host)"
          if let pct = h.firstIndex(of: "%") { h = String(h[..<pct]) }
          finish("\(h):\(port.rawValue)")
        } else {
          finish(FlutterError(code: "network", message: "could not resolve Mac address", details: nil))
        }
      case .failed(let e):
        finish(FlutterError(code: "network", message: e.localizedDescription, details: nil))
      default:
        break
      }
    }
    conn.start(queue: .global(qos: .userInitiated))
    DispatchQueue.global().asyncAfter(deadline: .now() + 6) {
      finish(FlutterError(code: "timeout", message: "timed out resolving Mac", details: nil))
    }
  }

  // MARK: - ICC-tagged JPEG export

  private func encodeJpeg(
    rgba: Data, width: Int, height: Int, colorSpace: Int, quality: Double, fileName: String, note: String
  ) throws -> [String: Any] {
    let csName = colorSpace == 1 ? CGColorSpace.displayP3 : CGColorSpace.sRGB
    guard let space = CGColorSpace(name: csName),
          let provider = CGDataProvider(data: rgba as CFData),
          let cg = CGImage(
            width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32,
            bytesPerRow: width * 4, space: space,
            bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
            provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent
          ) else {
      throw NSError(domain: "Latent", code: 1, userInfo: [NSLocalizedDescriptionKey: "could not construct CGImage"])
    }
    let url = FileManager.default.temporaryDirectory.appendingPathComponent(fileName)
    try? FileManager.default.removeItem(at: url)
    guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.jpeg.identifier as CFString, 1, nil) else {
      throw NSError(domain: "Latent", code: 2, userInfo: [NSLocalizedDescriptionKey: "could not create JPEG file"])
    }
    let props: [CFString: Any] = [
      kCGImageDestinationLossyCompressionQuality: quality,
      kCGImagePropertyTIFFDictionary: [
        kCGImagePropertyTIFFImageDescription: note,
        kCGImagePropertyTIFFSoftware: "Latent 0.1",
      ] as CFDictionary,
    ]
    CGImageDestinationAddImage(dest, cg, props as CFDictionary)
    guard CGImageDestinationFinalize(dest) else {
      throw NSError(domain: "Latent", code: 3, userInfo: [NSLocalizedDescriptionKey: "JPEG encoding failed"])
    }
    let attrs = try? FileManager.default.attributesOfItem(atPath: url.path)
    let bytes = (attrs?[.size] as? Int) ?? 0
    return ["path": url.path, "byteCount": bytes]
  }
}
