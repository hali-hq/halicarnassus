/// The paired Macs in the order they were paired, and the one chosen: the
/// `Hub`'s bookkeeping, apart from it so it can be tested (Android's
/// `MachineRegistry`).
struct MachineRegistry<Item: AnyObject> {
    private let idOf: (Item) -> String
    private(set) var items: [Item] = []
    /// The chosen Mac's id; nil only when there are none.
    private(set) var active: String?

    init(idOf: @escaping (Item) -> String) {
        self.idOf = idOf
    }

    subscript(id: String) -> Item? { items.first { idOf($0) == id } }

    /// Add `item` (last) or, for a Mac already here, put it in the old one's
    /// place, and choose it. Returns the one it replaced, if it's another.
    @discardableResult
    mutating func put(_ item: Item) -> Item? {
        let id = idOf(item)
        active = id
        guard let at = items.firstIndex(where: { idOf($0) == id }) else {
            items.append(item)
            return nil
        }
        let old = items[at]
        items[at] = item
        return old === item ? nil : old
    }

    /// Choose `id`, if it's here.
    @discardableResult
    mutating func select(_ id: String) -> Bool {
        guard self[id] != nil else { return false }
        active = id
        return true
    }

    /// Remove `id`. If it was the chosen one, the next one along is chosen
    /// (else the one before it; none when it was the last). Returns it.
    @discardableResult
    mutating func remove(_ id: String) -> Item? {
        guard let at = items.firstIndex(where: { idOf($0) == id }) else { return nil }
        let old = items.remove(at: at)
        if active == id {
            active = (at < items.count ? items[at] : items.last).map(idOf)
        }
        return old
    }

    /// Start over with `all` (the first of each id), choosing `chosen` if
    /// it's among them, else the first.
    mutating func reset(_ all: [Item], chosen: String?) {
        var seen = Set<String>()
        items = all.filter { seen.insert(idOf($0)).inserted }
        active = chosen.flatMap { self[$0] != nil ? $0 : nil } ?? items.first.map(idOf)
    }
}
