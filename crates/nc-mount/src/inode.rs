// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The inode table: what the mount knows of the remote tree.
//!
//! Nodes are linked by parent inode and name, so renaming a folder moves
//! its whole subtree at once. A node with a server file id gets the inode
//! number `file id + FILE_ID_BASE`: it is the same in every listing and
//! across renames (also renames made on the server). Nodes created on the
//! mount get numbers of their own and keep them after their upload.

use std::collections::{BTreeMap, HashMap};
use std::time::{Instant, SystemTime};

use crate::remote::RemoteEntry;

pub const ROOT: u64 = 1;
const FILE_ID_BASE: u64 = 2;
const LOCAL_BASE: u64 = 1 << 62;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}

#[derive(Clone, Debug)]
pub struct Listing {
    pub children: BTreeMap<String, u64>,
    pub fetched: Instant,
    /// [`InodeTable::generation`] when fetched.
    pub generation: u64,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub ino: u64,
    /// 0 for a node that is no longer in the tree (still known to the
    /// kernel) and for the root.
    pub parent: u64,
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub mtime: SystemTime,
    /// When the mount last saw anything of it change (a folder: its
    /// entries too). Moves at each change, whatever the clock does.
    pub ctime: SystemTime,
    pub etag: Option<String>,
    pub file_id: Option<u64>,
    pub permissions: String,
    pub encrypted: bool,
    /// Created on the mount and not on the server yet.
    pub local_only: bool,
    /// Out of the tree because it was deleted (or replaced) through the
    /// mount, not on the server.
    pub deleted_here: bool,
    /// When the attributes were last read from the server.
    pub fetched: Instant,
    /// The kernel's lookup count.
    pub nlookup: u64,
    pub listing: Option<Listing>,
}

impl Node {
    fn from_entry(ino: u64, parent: u64, e: &RemoteEntry) -> Self {
        Self {
            ino,
            parent,
            name: e.name.clone(),
            kind: if e.is_dir { Kind::Dir } else { Kind::File },
            size: e.size,
            mtime: e.mtime,
            ctime: SystemTime::now(),
            etag: e.etag.clone(),
            file_id: e.file_id,
            permissions: e.permissions.clone(),
            encrypted: e.encrypted,
            local_only: false,
            deleted_here: false,
            fetched: Instant::now(),
            nlookup: 0,
            listing: None,
        }
    }

    /// Something of the node changed.
    pub fn changed(&mut self) {
        // At least a microsecond later, which every clock can tell.
        let next = self.ctime + std::time::Duration::from_micros(1);
        self.ctime = SystemTime::now().max(next);
    }

    fn update(&mut self, e: &RemoteEntry) {
        if self.etag != e.etag
            || self.size != e.size
            || self.mtime != e.mtime
            || self.permissions != e.permissions
        {
            self.changed();
        }
        self.kind = if e.is_dir { Kind::Dir } else { Kind::File };
        self.size = e.size;
        self.mtime = e.mtime;
        self.etag = e.etag.clone();
        self.file_id = e.file_id.or(self.file_id);
        self.permissions = e.permissions.clone();
        self.encrypted = e.encrypted;
        self.local_only = false;
        self.fetched = Instant::now();
    }

    /// The server allows writing the file / creating in the folder.
    /// An empty permission string (old servers, or not reported) allows.
    pub fn writable(&self) -> bool {
        if self.encrypted {
            return false;
        }
        let p = &self.permissions;
        if p.is_empty() {
            return true;
        }
        match self.kind {
            Kind::File => p.contains('W'),
            Kind::Dir => p.contains('C') || p.contains('K'),
        }
    }
}

#[derive(Debug)]
pub struct InodeTable {
    nodes: HashMap<u64, Node>,
    next_local: u64,
    /// Bumped by [`Self::invalidate_all`]: listings of an older generation
    /// are stale.
    pub generation: u64,
    /// When [`Self::invalidate_all`] was last called: attributes fetched
    /// before are stale.
    invalidated: Instant,
}

impl InodeTable {
    pub fn new(root: &RemoteEntry) -> Self {
        let mut node = Node::from_entry(ROOT, 0, root);
        node.kind = Kind::Dir;
        node.name = String::new();
        let mut nodes = HashMap::new();
        nodes.insert(ROOT, node);
        Self {
            nodes,
            next_local: LOCAL_BASE,
            generation: 0,
            invalidated: Instant::now(),
        }
    }

    pub fn get(&self, ino: u64) -> Option<&Node> {
        self.nodes.get(&ino)
    }

    pub fn get_mut(&mut self, ino: u64) -> Option<&mut Node> {
        self.nodes.get_mut(&ino)
    }

    /// The path of a node relative to the mount root (`""` for the root),
    /// `None` for a node that is no longer in the tree.
    pub fn rel_path(&self, ino: u64) -> Option<String> {
        let mut parts = Vec::new();
        let mut cur = ino;
        while cur != ROOT {
            let n = self.nodes.get(&cur)?;
            if n.parent == 0 {
                return None;
            }
            parts.push(n.name.as_str());
            cur = n.parent;
        }
        parts.reverse();
        Some(parts.join("/"))
    }

    /// The child `name` of `parent` in its current listing.
    pub fn child(&self, parent: u64, name: &str) -> Option<u64> {
        self.nodes
            .get(&parent)?
            .listing
            .as_ref()?
            .children
            .get(name)
            .copied()
    }

    pub fn listing_fresh(&self, ino: u64, ttl: std::time::Duration) -> bool {
        self.nodes
            .get(&ino)
            .and_then(|n| n.listing.as_ref())
            .is_some_and(|l| l.generation == self.generation && l.fetched.elapsed() < ttl)
    }

    /// Whether the attributes of `ino` are recent, and no change was
    /// announced since they were fetched.
    pub fn attr_fresh(&self, ino: u64, ttl: std::time::Duration) -> bool {
        self.nodes
            .get(&ino)
            .is_some_and(|n| n.fetched.elapsed() < ttl && n.fetched >= self.invalidated)
    }

    /// Marks every listing and attribute stale (a push notification said
    /// files changed).
    pub fn invalidate_all(&mut self) {
        self.generation += 1;
        self.invalidated = Instant::now();
    }

    fn ino_for(&mut self, e: &RemoteEntry) -> u64 {
        match e.file_id {
            Some(id) => id + FILE_ID_BASE,
            None => self.alloc_local(),
        }
    }

    pub fn alloc_local(&mut self) -> u64 {
        self.next_local += 1;
        self.next_local
    }

    /// Replaces the listing of `dir` with what the server returned.
    /// `keep` says which existing children to keep although the server
    /// did not list them (files being created on the mount).
    pub fn apply_listing(
        &mut self,
        dir: u64,
        me: &RemoteEntry,
        children: &[RemoteEntry],
        keep: impl Fn(&Node) -> bool,
    ) {
        if let Some(n) = self.nodes.get_mut(&dir) {
            if dir != ROOT {
                let name = n.name.clone();
                n.update(me);
                n.name = name;
            } else if n.etag != me.etag {
                n.etag.clone_from(&me.etag);
                n.mtime = me.mtime;
                n.size = me.size;
                n.changed();
            }
        }
        let old: BTreeMap<String, u64> = self
            .nodes
            .get(&dir)
            .and_then(|n| n.listing.as_ref())
            .map(|l| l.children.clone())
            .unwrap_or_default();
        let mut new = BTreeMap::new();
        for e in children {
            if e.name.is_empty() {
                continue;
            }
            let existing = old.get(&e.name).copied().filter(|ino| {
                self.nodes.get(ino).is_some_and(|n| {
                    n.file_id.is_none() || e.file_id.is_none() || n.file_id == e.file_id
                })
            });
            let ino = match existing {
                Some(ino) => ino,
                None => self.ino_for(e),
            };
            match self.nodes.get_mut(&ino) {
                Some(n) => {
                    // Possibly moved here on the server: take it out of
                    // its old folder's listing.
                    if n.parent != dir || n.name != e.name {
                        let (op, oname) = (n.parent, n.name.clone());
                        n.parent = dir;
                        n.name = e.name.clone();
                        if op != 0
                            && op != dir
                            && let Some(l) =
                                self.nodes.get_mut(&op).and_then(|p| p.listing.as_mut())
                            && l.children.get(&oname) == Some(&ino)
                        {
                            l.children.remove(&oname);
                        }
                    }
                    let n = self.nodes.get_mut(&ino).expect("node");
                    n.update(e);
                }
                None => {
                    self.nodes.insert(ino, Node::from_entry(ino, dir, e));
                }
            }
            new.insert(e.name.clone(), ino);
        }
        for (name, ino) in old {
            let now = new.get(&name).copied();
            if now == Some(ino) {
                continue;
            }
            let Some(n) = self.nodes.get(&ino) else {
                continue;
            };
            if now.is_some() {
                // Replaced by another file of the same name. One edited here
                // keeps its place: its upload becomes a conflict copy.
                if n.parent == dir && n.name == name && !keep(n) {
                    self.detach(ino);
                }
                continue;
            }
            if n.parent == dir && keep(n) {
                new.insert(name, ino);
            } else if n.parent == dir {
                self.detach(ino);
            }
        }
        let generation = self.generation;
        if let Some(n) = self.nodes.get_mut(&dir) {
            n.listing = Some(Listing {
                children: new,
                fetched: Instant::now(),
                generation,
            });
        }
    }

    /// [`Self::detach`] for a node deleted through the mount.
    pub fn delete(&mut self, ino: u64) {
        if let Some(n) = self.nodes.get_mut(&ino) {
            n.deleted_here = true;
        }
        self.detach(ino);
    }

    /// Takes a node out of the tree (and its subtree); it is forgotten
    /// once the kernel no longer knows it.
    pub fn detach(&mut self, ino: u64) {
        let Some(n) = self.nodes.get_mut(&ino) else {
            return;
        };
        let (parent, name) = (n.parent, n.name.clone());
        n.parent = 0;
        let children: Vec<u64> = n
            .listing
            .take()
            .map(|l| l.children.into_values().collect())
            .unwrap_or_default();
        if parent != 0
            && let Some(p) = self.nodes.get_mut(&parent)
            && let Some(l) = p.listing.as_mut()
            && l.children.get(&name) == Some(&ino)
        {
            l.children.remove(&name);
            p.changed();
        }
        for c in children {
            self.detach(c);
        }
        self.drop_if_unused(ino);
    }

    /// Adds a node created on the mount (or by a request of the mount) to
    /// the listing of `parent`, replacing what had that name.
    pub fn insert_child(&mut self, parent: u64, mut node: Node) -> u64 {
        if let Some(old) = self.child(parent, &node.name) {
            self.delete(old);
        }
        let ino = node.ino;
        node.parent = parent;
        let name = node.name.clone();
        if let Some(existing) = self.nodes.get_mut(&ino) {
            node.nlookup = existing.nlookup;
        }
        self.nodes.insert(ino, node);
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.changed();
            p.listing
                .get_or_insert_with(|| Listing {
                    children: BTreeMap::new(),
                    fetched: Instant::now(),
                    generation: 0,
                })
                .children
                .insert(name, ino);
        }
        ino
    }

    /// A new node for an entry the mount itself created on the server.
    pub fn node_for(&mut self, parent: u64, e: &RemoteEntry) -> Node {
        let ino = self.ino_for(e);
        Node::from_entry(ino, parent, e)
    }

    /// Moves `ino` to `new_parent/new_name`, replacing what was there.
    pub fn rename(&mut self, ino: u64, new_parent: u64, new_name: &str) {
        if let Some(old) = self.child(new_parent, new_name)
            && old != ino
        {
            self.delete(old);
        }
        let Some(n) = self.nodes.get_mut(&ino) else {
            return;
        };
        let (op, oname) = (n.parent, n.name.clone());
        n.parent = new_parent;
        n.name = new_name.to_owned();
        n.changed();
        if let Some(p) = self.nodes.get_mut(&op) {
            p.changed();
            if let Some(l) = p.listing.as_mut()
                && l.children.get(&oname) == Some(&ino)
            {
                l.children.remove(&oname);
            }
        }
        if let Some(p) = self.nodes.get_mut(&new_parent) {
            p.changed();
            if let Some(l) = p.listing.as_mut() {
                l.children.insert(new_name.to_owned(), ino);
            }
        }
    }

    pub fn add_lookup(&mut self, ino: u64) {
        if let Some(n) = self.nodes.get_mut(&ino) {
            n.nlookup += 1;
        }
    }

    pub fn forget(&mut self, ino: u64, n: u64) {
        if let Some(node) = self.nodes.get_mut(&ino) {
            node.nlookup = node.nlookup.saturating_sub(n);
        }
        self.drop_if_unused(ino);
    }

    fn drop_if_unused(&mut self, ino: u64) {
        if ino != ROOT
            && self
                .nodes
                .get(&ino)
                .is_some_and(|n| n.parent == 0 && n.nlookup == 0)
        {
            self.nodes.remove(&ino);
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, id: u64, dir: bool) -> RemoteEntry {
        RemoteEntry {
            name: name.into(),
            is_dir: dir,
            size: 1,
            mtime: SystemTime::UNIX_EPOCH,
            etag: Some(format!("e{id}")),
            file_id: Some(id),
            permissions: "RGDNVWCK".into(),
            encrypted: false,
        }
    }

    fn table() -> InodeTable {
        InodeTable::new(&e("", 1, true))
    }

    #[test]
    fn inodes_come_from_file_ids_and_paths_from_parents() {
        let mut t = table();
        t.apply_listing(
            ROOT,
            &e("", 1, true),
            &[e("a", 10, true), e("f", 11, false)],
            |_| false,
        );
        let a = t.child(ROOT, "a").unwrap();
        assert_eq!(a, 10 + FILE_ID_BASE);
        t.apply_listing(a, &e("a", 10, true), &[e("x.png", 12, false)], |_| false);
        let x = t.child(a, "x.png").unwrap();
        assert_eq!(t.rel_path(x).as_deref(), Some("a/x.png"));
        assert_eq!(t.rel_path(ROOT).as_deref(), Some(""));
    }

    #[test]
    fn a_server_side_move_keeps_the_inode() {
        let mut t = table();
        t.apply_listing(
            ROOT,
            &e("", 1, true),
            &[e("a", 10, true), e("b", 11, true)],
            |_| false,
        );
        let (a, b) = (t.child(ROOT, "a").unwrap(), t.child(ROOT, "b").unwrap());
        t.apply_listing(a, &e("a", 10, true), &[e("f", 20, false)], |_| false);
        let f = t.child(a, "f").unwrap();
        // f moved to b/g on the server; b is listed first
        t.apply_listing(b, &e("b", 11, true), &[e("g", 20, false)], |_| false);
        assert_eq!(t.child(b, "g"), Some(f));
        assert_eq!(t.child(a, "f"), None);
        assert_eq!(t.rel_path(f).as_deref(), Some("b/g"));
    }

    #[test]
    fn vanished_children_are_detached_unless_kept() {
        let mut t = table();
        t.apply_listing(
            ROOT,
            &e("", 1, true),
            &[e("a", 10, false), e("b", 11, false)],
            |_| false,
        );
        let a = t.child(ROOT, "a").unwrap();
        t.add_lookup(a);
        let local = t.alloc_local();
        let mut n = t.node_for(ROOT, &e("new", 0, false));
        n.ino = local;
        n.file_id = None;
        n.local_only = true;
        t.insert_child(ROOT, n);
        t.apply_listing(ROOT, &e("", 1, true), &[e("b", 11, false)], |n| {
            n.local_only
        });
        assert_eq!(t.child(ROOT, "a"), None);
        assert_eq!(t.child(ROOT, "new"), Some(local));
        // still known to the kernel: kept until forgotten
        assert!(t.get(a).is_some());
        assert_eq!(t.rel_path(a), None);
        t.forget(a, 1);
        assert!(t.get(a).is_none());
    }

    #[test]
    fn renaming_a_folder_moves_its_subtree() {
        let mut t = table();
        t.apply_listing(
            ROOT,
            &e("", 1, true),
            &[e("a", 10, true), e("b", 11, false)],
            |_| false,
        );
        let a = t.child(ROOT, "a").unwrap();
        t.apply_listing(a, &e("a", 10, true), &[e("f", 20, false)], |_| false);
        let f = t.child(a, "f").unwrap();
        t.rename(a, ROOT, "b");
        assert_eq!(t.rel_path(f).as_deref(), Some("b/f"));
        assert_eq!(t.child(ROOT, "a"), None);
        assert_eq!(t.child(ROOT, "b"), Some(a));
    }

    #[test]
    fn invalidation_makes_listings_stale() {
        let mut t = table();
        t.apply_listing(ROOT, &e("", 1, true), &[], |_| false);
        let ttl = std::time::Duration::from_secs(60);
        assert!(t.listing_fresh(ROOT, ttl));
        t.invalidate_all();
        assert!(!t.listing_fresh(ROOT, ttl));
    }

    #[test]
    fn permissions() {
        let mut n = Node::from_entry(5, ROOT, &e("f", 3, false));
        assert!(n.writable());
        n.permissions = "RGDNV".into();
        assert!(!n.writable());
        n.permissions.clear();
        assert!(n.writable());
        n.encrypted = true;
        assert!(!n.writable());
    }
}
