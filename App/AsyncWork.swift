import Foundation

enum ArtworkSize {
    // Decode for the displayed long edge, allowing a little room for cropping.
    static func pixels(edge:CGFloat,scale:CGFloat) -> Int {
        let target = edge * scale * 1.08
        return [160,240,360,480,640,800,960,1200,1440].first { CGFloat($0) >= target } ?? 1440
    }
}

// FIFO admission without polling. A cancelled waiter never consumes a slot.
@MainActor
final class WorkQueue {
    private var available:Int
    private var waiting = [(UUID,CheckedContinuation<Bool,Never>)]()

    #if !os(iOS)
    var waitingCount:Int { waiting.count }
    #endif

    init(limit:Int) {
        precondition(limit > 0)
        available = limit
    }

    func acquire() async -> Bool {
        guard !Task.isCancelled else { return false }
        if available > 0 { available -= 1; return true }
        let id = UUID()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                waiting.append((id,continuation))
            }
        } onCancel: {
            Task { @MainActor in
                guard let index = self.waiting.firstIndex(where:{ $0.0 == id }) else { return }
                self.waiting.remove(at:index).1.resume(returning:false)
            }
        }
    }

    func release() {
        if waiting.isEmpty { available += 1 }
        else { waiting.removeFirst().1.resume(returning:true) }
    }
}

// Share work only while there are interested callers. If the final subscriber
// leaves, a later request gets a new generation even if cancellation is slow.
actor SharedLoads<Key:Hashable & Sendable, Output:Sendable> {
    private struct Flight {
        let generation:UUID
        let task:Task<Void,Never>
        var subscribers:[UUID:CheckedContinuation<Output,Error>]
    }
    private var flights = [Key:Flight]()

    #if !os(iOS)
    func count(for key:Key) -> Int { flights[key]?.subscribers.count ?? 0 }
    #endif

    func value(for key:Key, operation:@escaping @Sendable () async throws -> Output) async throws -> Output {
        try Task.checkCancellation()
        let id = UUID()
        let value:Output = try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                if flights[key] != nil {
                    flights[key]?.subscribers[id] = continuation
                    return
                }
                let generation = UUID()
                let task = Task {
                    let result:Result<Output,Error>
                    do { result = .success(try await operation()) }
                    catch { result = .failure(error) }
                    guard let work = flights[key], work.generation == generation else { return }
                    flights[key] = nil
                    for subscriber in work.subscribers.values { subscriber.resume(with:result) }
                }
                flights[key] = Flight(generation:generation,task:task,subscribers:[id:continuation])
            }
        } onCancel: {
            Task { await self.cancel(key,id) }
        }
        try Task.checkCancellation()
        return value
    }

    private func cancel(_ key:Key,_ id:UUID) {
        guard let subscriber = flights[key]?.subscribers.removeValue(forKey:id) else { return }
        if let work = flights[key], work.subscribers.isEmpty {
            flights[key] = nil
            work.task.cancel()
        }
        subscriber.resume(throwing:CancellationError())
    }
}
