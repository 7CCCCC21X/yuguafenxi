//! 磁盘还剩多少。缓存一直在长(全部 110 个市场大约每天 0.2 GB), 写满了就没法再同步, 所以剩得不多时先在页面上提醒,
//! 再少就不补以前的日子(今天、昨天照常), 快写满时停止同步, 给清理老数据、存观察列表和备注留出地方。

use std::path::Path;

use serde::Serialize;

const MB: u64 = 1 << 20;
const GB: u64 = 1 << 30;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Disk {
    /// 缓存占多少(主库 + WAL)
    pub db: u64,
    /// 缓存文件里空着的(删掉老数据空出来的: 文件不会变小, 但会接着用)
    pub spare: u64,
    /// 磁盘(挂的卷)还剩多少、一共多大
    pub free: u64,
    pub total: u64,
}

/// 地方够不够(后面的更紧张)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Room {
    Plenty,
    /// 剩得不多了: 只提醒
    Low,
    /// 很少了: 不补以前的日子
    Tight,
    /// 快写满了: 停止同步
    Full,
}

impl Disk {
    pub fn room(&self) -> Room {
        // 小盘按比例, 大盘封顶
        let line = |percent: u64, cap: u64| (self.total / 100 * percent).min(cap);
        let left = self.free + self.spare;
        // 就算缓存文件里有空地方, 写的时候 WAL 也要占磁盘
        if left < line(3, 128 * MB) || self.free < line(1, 32 * MB) {
            Room::Full
        } else if left < line(10, GB) {
            Room::Tight
        } else if left < line(20, 2 * GB) {
            Room::Low
        } else {
            Room::Plenty
        }
    }

    /// `磁盘还剩 0.42 GB(共 5.00 GB), 缓存占 4.31 GB`
    pub fn describe(&self) -> String {
        let spare = if self.spare >= 10 * MB { format!("(里面有 {} 空着, 会接着用)", size(self.spare)) } else { String::new() };
        format!("磁盘还剩 {}(共 {}), 缓存占 {}{spare}", size(self.free), size(self.total), size(self.db))
    }
}

pub fn size(b: u64) -> String {
    if b >= GB {
        format!("{:.2} GB", b as f64 / GB as f64)
    } else {
        format!("{} MB", b / MB)
    }
}

/// 缓存文件(主库 + WAL)多大
pub fn db_size(db: &Path) -> u64 {
    ["", "-wal"].iter().filter_map(|tail| std::fs::metadata(format!("{}{tail}", db.display())).ok()).map(|m| m.len()).sum()
}

/// `path` 所在的磁盘(卷): (还能用多少, 一共多大); 看不到的返回 None
#[cfg(unix)]
pub fn space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: c 是以 0 结尾的路径; s 是一块够大的内存, 系统调用成功(返回 0)才读它
    let s = unsafe {
        if libc::statvfs(c.as_ptr(), s.as_mut_ptr()) != 0 {
            return None;
        }
        s.assume_init()
    };
    #[allow(clippy::unnecessary_cast)] // macOS 上这几个数是 32 位的
    let (unit, avail, total) = (s.f_frsize as u64, s.f_bavail as u64, s.f_blocks as u64);
    (unit > 0 && total > 0).then(|| (avail * unit, total * unit))
}
#[cfg(not(unix))]
pub fn space(_: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(free: u64, spare: u64, total: u64) -> Room {
        Disk { db: 0, spare, free, total }.room()
    }

    #[test]
    fn room_levels() {
        // 5 GB 的卷: 剩 1 GB 开始提醒, 512 MB 不补历史, 128 MB 停
        assert_eq!(disk(2 * GB, 0, 5 * GB), Room::Plenty);
        assert_eq!(disk(900 * MB, 0, 5 * GB), Room::Low);
        assert_eq!(disk(400 * MB, 0, 5 * GB), Room::Tight);
        assert_eq!(disk(100 * MB, 0, 5 * GB), Room::Full);
        // 清理过老数据: 文件没变小, 但里面有地方
        assert_eq!(disk(100 * MB, 2 * GB, 5 * GB), Room::Plenty);
        // 空地方再多, 磁盘一点不剩时 WAL 也写不了
        assert_eq!(disk(10 * MB, 2 * GB, 5 * GB), Room::Full);
        // 0.5 GB 的小卷按比例, 不会一上来就说满了; 1 TB 的盘剩 3 GB 还够用半个月
        assert_eq!(disk(400 * MB, 0, 500 * MB), Room::Plenty);
        assert_eq!(disk(3 * GB, 0, 1000 * GB), Room::Plenty);
        assert!(Room::Full > Room::Tight && Room::Tight > Room::Low && Room::Low > Room::Plenty);
    }

    #[test]
    fn reads_the_real_disk() {
        let (free, total) = space(&std::env::temp_dir()).unwrap();
        assert!(total > 0 && free <= total);
        assert_eq!(space(Path::new("/没有这个目录/x")), None);
        assert_eq!((size(430 * MB), size(5 * GB + 512 * MB)), ("430 MB".to_string(), "5.50 GB".to_string()));
    }
}
