import Foundation
import CoreGraphics
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// Latest-wins background renderer: while a render runs, newer requests replace the queued
/// one, so dragging a slider never builds a backlog. Supports optional simultaneous
/// before-image rendering for interactive split-view comparisons.
final class LiveRenderer: ObservableObject, @unchecked Sendable {
    @Published private(set) var image: CGImage?
    @Published private(set) var beforeImage: CGImage?
    @Published private(set) var error: String?
    @Published private(set) var lastMillis: Double = 0

    private struct Job {
        let params: EditParams
        let beforeParams: EditParams?
        let maxWidth: Int
        let maxHeight: Int
        let colorSpace: OutputColorSpace
    }

    private let core: Core
    private let asset: String
    private let queue = DispatchQueue(label: "latent.render", qos: .userInteractive)
    private let lock = NSLock()
    private var pending: Job?
    private var running = false
    private var lastBeforeKey: String?
    private var cachedBefore: CGImage?

    init(core: Core, asset: String) {
        self.core = core
        self.asset = asset
    }

    func request(
        _ params: EditParams,
        beforeParams: EditParams? = nil,
        maxWidth: Int,
        maxHeight: Int,
        colorSpace: OutputColorSpace = .preferredDisplay
    ) {
        lock.lock()
        pending = Job(params: params, beforeParams: beforeParams, maxWidth: maxWidth, maxHeight: maxHeight, colorSpace: colorSpace)
        let start = !running
        running = true
        lock.unlock()
        if start { queue.async { self.drain() } }
    }

    private func drain() {
        while true {
            lock.lock()
            guard let job = pending else {
                running = false
                lock.unlock()
                return
            }
            pending = nil
            lock.unlock()
            let t0 = CFAbsoluteTimeGetCurrent()
            do {
                let img = try core.render(
                    asset: asset,
                    params: job.params,
                    maxWidth: job.maxWidth,
                    maxHeight: job.maxHeight,
                    colorSpace: job.colorSpace
                )
                var beforeImg: CGImage? = nil
                if let bp = job.beforeParams {
                    let key = "\(bp.json)|\(job.maxWidth)x\(job.maxHeight)|\(job.colorSpace.rawValue)"
                    if key == lastBeforeKey, let hit = cachedBefore {
                        beforeImg = hit
                    } else {
                        let rendered = try core.render(
                            asset: asset,
                            params: bp,
                            maxWidth: job.maxWidth,
                            maxHeight: job.maxHeight,
                            colorSpace: job.colorSpace
                        )
                        lastBeforeKey = key
                        cachedBefore = rendered
                        beforeImg = rendered
                    }
                }
                let ms = (CFAbsoluteTimeGetCurrent() - t0) * 1000
                DispatchQueue.main.async {
                    self.image = img
                    self.beforeImage = beforeImg
                    self.error = nil
                    self.lastMillis = ms
                }
            } catch {
                DispatchQueue.main.async { self.error = error.localizedDescription }
            }
        }
    }
}

/// Memory + disposable disk cache of library thumbnails rendered from smart previews with current edits.
final class ThumbnailCache: @unchecked Sendable {
    static let shared = ThumbnailCache()
    private let cache = NSCache<NSString, CGImageBox>()
    private let queue = DispatchQueue(label: "latent.thumbs", qos: .userInitiated, attributes: .concurrent)
    private let semaphore = DispatchSemaphore(value: 3)
    private let diskDir: URL? = {
        guard let base = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first else { return nil }
        let dir = base.appendingPathComponent("LatentThumbs", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }()

    final class CGImageBox { let image: CGImage; init(_ i: CGImage) { image = i } }

    private func diskURL(for key: String) -> URL? {
        guard let diskDir else { return nil }
        // Stable FNV-1a 64-bit hex filename so keys with JSON punctuation stay filesystem-safe.
        var h: UInt64 = 14695981039346656037
        for b in key.utf8 {
            h ^= UInt64(b)
            h = h &* 1099511628211
        }
        return diskDir.appendingPathComponent(String(format: "%016llx.jpg", h))
    }

    private func readDisk(_ url: URL) -> CGImage? {
        guard let src = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
        return CGImageSourceCreateImageAtIndex(src, 0, nil)
    }

    private func writeDisk(_ img: CGImage, to url: URL) {
        guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.jpeg.identifier as CFString, 1, nil) else { return }
        CGImageDestinationAddImage(dest, img, [kCGImageDestinationLossyCompressionQuality: 0.85] as CFDictionary)
        CGImageDestinationFinalize(dest)
    }

    func image(
        core: Core,
        asset: Asset,
        size: Int,
        colorSpace: OutputColorSpace = .preferredDisplay,
        completion: @escaping (CGImage?) -> Void
    ) {
        let rawKey = "\(asset.asset_id)|\(asset.params)|\(size)|\(colorSpace.rawValue)"
        let key = rawKey as NSString
        if let hit = cache.object(forKey: key) { completion(hit.image); return }
        queue.async {
            if let url = self.diskURL(for: rawKey), let diskHit = self.readDisk(url) {
                self.cache.setObject(CGImageBox(diskHit), forKey: key)
                DispatchQueue.main.async { completion(diskHit) }
                return
            }
            self.semaphore.wait()
            defer { self.semaphore.signal() }
            if let hit = self.cache.object(forKey: key) {
                DispatchQueue.main.async { completion(hit.image) }
                return
            }
            let img = try? core.render(
                asset: asset.asset_id,
                params: asset.editParams,
                maxWidth: size,
                maxHeight: size,
                colorSpace: colorSpace
            )
            if let img {
                self.cache.setObject(CGImageBox(img), forKey: key)
                if let url = self.diskURL(for: rawKey) {
                    self.writeDisk(img, to: url)
                }
            }
            DispatchQueue.main.async { completion(img) }
        }
    }
}
