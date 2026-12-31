import ImageIO
import SwiftUI
import UIKit

// Network loads can overlap. Serialize only decoding so a grid of new posters
// doesn't start a full-resolution decode on every core at once.
actor ArtworkLoader {
    static let shared = ArtworkLoader()
    private let cache = NSCache<NSString,UIImage>()
    private struct Request: Hashable, Sendable {
        let url:URL
        let policy:UInt
        let timeout:TimeInterval
    }
    private let downloads = SharedLoads<Request,Data>()

    private init() {
        cache.totalCostLimit = 36 * 1024 * 1024
        cache.countLimit = 80
    }

    func image(at url:URL, pixels:Int, timeout:TimeInterval = 15,
               cachePolicy:URLRequest.CachePolicy = .useProtocolCachePolicy) async throws -> UIImage {
        try Task.checkCancellation()
        let key = "\(pixels):\(url.absoluteString)" as NSString
        if let cached = cache.object(forKey:key) { return cached }
        let request = URLRequest(url:url,cachePolicy:cachePolicy,timeoutInterval:timeout)
        let download = Request(url:url,policy:cachePolicy.rawValue,timeout:timeout)
        let data = try await downloads.value(for:download) {
            let (bytes,response) = try await URLSession.shared.data(for:request)
            try Task.checkCancellation()
            guard (response as? HTTPURLResponse)?.statusCode == 200 else { throw URLError(.badServerResponse) }
            return bytes
        }
        try Task.checkCancellation()
        if let cached = cache.object(forKey:key) { return cached }
        let image = try decode(data,pixels:pixels)
        if let cg = image.cgImage {
            cache.setObject(image,forKey:key,cost:cg.bytesPerRow * cg.height)
        }
        return image
    }

    // Account-specific artwork stays out of the shared public image cache.
    func cloudImage(_ base64:String) throws -> UIImage {
        try Task.checkCancellation()
        guard let data = Data(base64Encoded:base64) else { throw URLError(.cannotDecodeContentData) }
        return try decode(data,pixels:360)
    }

    private func decode(_ data:Data,pixels:Int) throws -> UIImage {
        let options: [CFString:Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways:true,
            kCGImageSourceCreateThumbnailWithTransform:true,
            kCGImageSourceThumbnailMaxPixelSize:pixels,
            kCGImageSourceShouldCacheImmediately:true
        ]
        guard let source = CGImageSourceCreateWithData(data as CFData,nil),
              let cg = CGImageSourceCreateThumbnailAtIndex(source,0,options as CFDictionary) else {
            throw URLError(.cannotDecodeContentData)
        }
        return UIImage(cgImage:cg)
    }
}

struct Artwork<Content:View>: View {
    let url: URL?
    let pixels: Int
    var animation: Animation? = nil
    @ViewBuilder var content: (AsyncImagePhase) -> Content
    private struct Identity:Hashable {
        let url:URL?
        let pixels:Int
    }
    private var identity:Identity { Identity(url:url,pixels:pixels) }
    @State private var loaded:Identity?
    @State private var phase = AsyncImagePhase.empty

    var body: some View {
        content(loaded?.url == url ? phase : .empty)
            .task(id:identity) {
                let current = identity
                guard let url, url.scheme != nil, loaded != current || phase.image == nil else { return }
                do {
                    let image = try await ArtworkLoader.shared.image(at:url,pixels:pixels)
                    try Task.checkCancellation()
                    withAnimation(animation) {
                        loaded = current
                        phase = .success(Image(uiImage:image))
                    }
                } catch {
                    guard !Task.isCancelled else { return }
                    loaded = current
                    phase = .failure(error)
                }
            }
    }
}
