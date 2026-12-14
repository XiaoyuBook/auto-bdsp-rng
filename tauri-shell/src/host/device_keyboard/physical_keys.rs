//! PAD-01 / SPEC-LOCK：在原始物理输入层维护按下时的 VK，不改变钩子去重及串口仲裁。

use std::{
    collections::{BTreeSet, HashMap, hash_map::Entry},
    hash::Hash,
};

pub(super) struct PhysicalKeys<D> {
    held: HashMap<(D, u32), u8>,
}

impl<D> Default for PhysicalKeys<D> {
    fn default() -> Self {
        Self {
            held: HashMap::new(),
        }
    }
}

impl<D: Copy + Eq + Hash> PhysicalKeys<D> {
    /// 布局、Shift 或 NumLock 可在按住期间变化；松开及连发沿用原 VK。
    /// 未观察到按下的松开仍允许由现行映射释放，保留刚进入前台或启用时的兼容行为。
    pub(super) fn edge(
        &mut self,
        device: D,
        scan: u32,
        down: bool,
        translate: impl FnOnce() -> Option<u8>,
    ) -> Option<u8> {
        if down {
            return match self.held.entry((device, scan)) {
                Entry::Occupied(entry) => Some(*entry.get()),
                Entry::Vacant(entry) => Some(*entry.insert(translate()?)),
            };
        }
        let vk = self.held.remove(&(device, scan)).or_else(translate)?;
        (!self.held.values().any(|&held| held == vk)).then_some(vk)
    }

    /// 拔掉设备不一定产生逐键松开；只释放该设备是最后持有者的映射键。
    pub(super) fn forget(&mut self, device: D) -> Vec<u8> {
        let mut released = BTreeSet::new();
        self.held.retain(|&(owner, _), &mut vk| {
            if owner == device {
                released.insert(vk);
                false
            } else {
                true
            }
        });
        released.retain(|vk| !self.held.values().any(|held| held == vk));
        released.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad01_release_always_uses_key_down_mapping() {
        // 小键盘 1 在 NumLock/Shift 改变后可从 VK_NUMPAD1 变为 VK_END。枚举两方向及布局差异，
        // 也覆盖松开时得不到有效映射。释放后下一次按下才使用新的实时映射。
        for first in [0x61, 0x23, b'Q', b'A'] {
            for later in [None, Some(0x61), Some(0x23), Some(b'Q'), Some(b'A')] {
                let mut keys = PhysicalKeys::default();
                assert_eq!(keys.edge(1, 0x4F, true, || Some(first)), Some(first));
                assert_eq!(keys.edge(1, 0x4F, true, || later), Some(first));
                assert_eq!(keys.edge(1, 0x4F, false, || later), Some(first));
                assert_eq!(keys.edge(1, 0x4F, true, || later), later);
            }
        }
    }

    #[test]
    fn pad01_removal_releases_only_last_physical_owner() {
        for reverse in [false, true] {
            let mut keys = PhysicalKeys::default();
            for (device, scan, vk) in [(1, 7, b'C'), (1, 8, b'L'), (2, 9, b'L')] {
                assert_eq!(keys.edge(device, scan, true, || Some(vk)), Some(vk));
            }
            if reverse {
                assert!(keys.forget(2).is_empty());
                assert_eq!(keys.forget(1), [b'C', b'L']);
            } else {
                assert_eq!(keys.forget(1), [b'C']);
                assert_eq!(keys.edge(2, 9, false, || None), Some(b'L'));
            }
            assert!(keys.forget(1).is_empty());
            assert!(keys.forget(2).is_empty());
            assert_eq!(keys.edge(3, 7, false, || Some(b'C')), Some(b'C'));
        }
    }
}
