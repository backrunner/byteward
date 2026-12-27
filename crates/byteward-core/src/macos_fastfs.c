#include <sys/attr.h>
#include <sys/vnode.h>
#include <sys/stat.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/sysctl.h>
#include <pthread/qos.h>
#include <fcntl.h>
#include <unistd.h>
#include <stdint.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <time.h>

#include <CoreFoundation/CoreFoundation.h>
#include <CoreServices/CoreServices.h>
#include <dispatch/dispatch.h>

#ifdef __aarch64__
#include <arm_neon.h>
#endif

// Fallback macro definitions if older SDK headers omit any extended APFS bits
#ifndef FSOPT_ATTR_CMN_EXTENDED
#define FSOPT_ATTR_CMN_EXTENDED 0x00000020
#endif
#ifndef ATTR_CMNEXT_CLONEID
#define ATTR_CMNEXT_CLONEID 0x00000100
#endif
#ifndef ATTR_CMNEXT_EXT_FLAGS
#define ATTR_CMNEXT_EXT_FLAGS 0x00000200
#endif
#ifndef EF_MAY_SHARE_BLOCKS
#define EF_MAY_SHARE_BLOCKS 0x00000001
#endif
#ifndef EF_IS_PURGEABLE
#define EF_IS_PURGEABLE 0x00000008
#endif
#ifndef SF_FIRMLINK
#define SF_FIRMLINK 0x00800000
#endif
#ifndef SF_DATALESS
#define SF_DATALESS 0x40000000
#endif

// Extension buckets matching Rust scanner::arena::EXT_BUCKET_*
enum {
    BW_EXT_BUILD      = 0,
    BW_EXT_CACHE_LOG  = 1,
    BW_EXT_ARCHIVE    = 2,
    BW_EXT_SOURCE     = 3,
    BW_EXT_DOCUMENT   = 4,
    BW_EXT_MEDIA      = 5,
    BW_EXT_WEIGHTS_DB = 6,
    BW_EXT_OTHER      = 7
};

// Empirically verified XNU FSOPT_PACK_INVAL_ATTRS fixed-offset structs
typedef struct __attribute__((packed)) {
    uint32_t length;
    attribute_set_t returned;
    uint32_t err;
    attrreference_t name_ref;
    dev_t dev;
    fsobj_type_t obj_type;
    struct timespec mtime;
    uint32_t flags;
    uint64_t file_id;
} bw_cmn_hdr_t;

typedef struct __attribute__((packed)) {
    uint32_t dir_entrycount;
    uint32_t dir_mntstatus;
    uint64_t clone_id;
    uint32_t ext_flags;
} bw_dir_tail_t;

typedef struct __attribute__((packed)) {
    uint32_t file_nlink;
    off_t file_allocsize;
    uint64_t clone_id;
    uint32_t ext_flags;
} bw_file_tail_t;

// Volume storage profile & APFS volume-group topology
typedef struct {
    int32_t root_dev;
    int32_t apfs_data_dev;
    uint64_t total_bytes;
    uint64_t used_bytes;
    uint64_t raw_avail_bytes;
    uint64_t important_avail_bytes;
    uint64_t purgeable_bytes;
    uint64_t vm_swap_bytes;
    uint32_t recommended_threads;
    bool is_apfs;
    bool is_local;
    bool is_internal;
    bool is_rotational;
    char volume_uuid[64];
} bw_volume_profile_t;

// Aggregated directory summary returned in ONE shot from C to Rust
typedef struct __attribute__((aligned(16))) {
    uint64_t bucket_bytes[8];
    uint32_t bucket_counts[8];
    uint64_t stale_90d_bytes;
    uint64_t stale_180d_bytes;
    uint64_t max_single_file_bytes;
    uint64_t own_total_bytes;
    uint64_t own_small_bytes;
    uint64_t shared_dedup_bytes;
    uint64_t purgeable_bytes;
    int64_t  latest_mtime;
    uint32_t own_file_count;
    uint32_t own_small_count;
    uint32_t empty_subdirs_count;
    uint32_t dataless_stub_count;
    uint8_t  has_git_repo;
    uint8_t  has_project_manifest;
    uint8_t  permission_denied;
    uint8_t  reserved_pad;
} bw_dir_batch_summary_t;

// Callback invoked ONLY for non-empty valid subdirectories
typedef void (*bw_subdir_emit_cb)(
    void *ctx,
    const char *name,
    uint32_t name_len,
    int32_t dev,
    uint32_t entry_count_hint,
    uint32_t flags
);

// Callback invoked ONLY for large files >= min_large_bytes
typedef void (*bw_large_file_emit_cb)(
    void *ctx,
    const char *name,
    uint32_t name_len,
    uint64_t alloc_bytes,
    int64_t mtime_sec,
    uint32_t bucket,
    uint32_t is_shared_or_purgeable
);

// Callback invoked ONLY when nlink > 1 or (ext_flags & EF_MAY_SHARE_BLOCKS) != 0
// Returns true if this is the FIRST time seeing this physical inode/clone (count bytes),
// or false if already counted elsewhere (fold into shared_dedup_bytes).
typedef bool (*bw_dedup_check_cb)(
    void *ctx,
    int32_t dev,
    uint64_t dedup_id,
    bool is_clone
);

void bw_init_rlimit_nofile(void) {
    struct rlimit rl;
    if (getrlimit(RLIMIT_NOFILE, &rl) == 0) {
        rlim_t target = 10240;
        if (rl.rlim_max != RLIM_INFINITY && rl.rlim_max < target) {
            target = rl.rlim_max;
        }
        if (rl.rlim_cur < target) {
            rl.rlim_cur = target;
            (void)setrlimit(RLIMIT_NOFILE, &rl);
        }
    }
}

void bw_configure_scanner_thread(int is_focus_worker, int throttle_disk_io) {
    if (is_focus_worker) {
        (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED, 0);
        (void)setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, IOPOL_STANDARD);
    } else {
        (void)pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0);
        (void)setiopolicy_np(
            IOPOL_TYPE_DISK,
            IOPOL_SCOPE_THREAD,
            throttle_disk_io ? IOPOL_THROTTLE : IOPOL_UTILITY
        );
    }
    // Never trigger iCloud / FileProvider network downloads during disk scans
    (void)setiopolicy_np(
        IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
        IOPOL_SCOPE_THREAD,
        IOPOL_MATERIALIZE_DATALESS_FILES_OFF
    );
    // Zero metadata writeback I/O for access timestamps
    (void)setiopolicy_np(
        IOPOL_TYPE_VFS_ATIME_UPDATES,
        IOPOL_SCOPE_THREAD,
        IOPOL_ATIME_UPDATES_OFF
    );
}

int bw_openat_dir_readonly(int parent_fd, const char *name_or_path) {
    if (parent_fd >= 0) {
        return openat(parent_fd, name_or_path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    }
    return open(name_or_path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
}

void bw_close_fd(int fd) {
    if (fd >= 0) {
        (void)close(fd);
    }
}

int bw_probe_volume_profile(const char *target_path, bw_volume_profile_t *out) {
    if (!target_path || !out) {
        return -1;
    }
    memset(out, 0, sizeof(*out));
    out->apfs_data_dev = -1;

    struct stat st;
    if (lstat(target_path, &st) != 0) {
        return -1;
    }
    out->root_dev = (int32_t)st.st_dev;

    struct statfs sfs;
    if (statfs(target_path, &sfs) == 0) {
        uint64_t bsize = (uint64_t)sfs.f_bsize;
        out->total_bytes = (uint64_t)sfs.f_blocks * bsize;
        out->raw_avail_bytes = (uint64_t)sfs.f_bavail * bsize;
        out->important_avail_bytes = out->raw_avail_bytes;
        out->used_bytes = out->total_bytes > out->raw_avail_bytes
            ? (out->total_bytes - out->raw_avail_bytes)
            : 0ULL;
        out->is_local = (sfs.f_flags & MNT_LOCAL) != 0;
        out->is_apfs = (strcmp(sfs.f_fstypename, "apfs") == 0);
        snprintf(
            out->volume_uuid,
            sizeof(out->volume_uuid),
            "fsid-%08x-%08x",
            (uint32_t)sfs.f_fsid.val[0],
            (uint32_t)sfs.f_fsid.val[1]
        );
    }

    // When scanning "/" (or inside root APFS volume group), bind Data firmlink device & VM volume usage
    if (strcmp(target_path, "/") == 0) {
        struct stat data_st;
        if (stat("/System/Volumes/Data", &data_st) == 0) {
            out->apfs_data_dev = (int32_t)data_st.st_dev;
        }
        struct statfs vm_sfs;
        if (statfs("/System/Volumes/VM", &vm_sfs) == 0 && strcmp(vm_sfs.f_fstypename, "apfs") == 0) {
            // Compute physical bytes inside /System/Volumes/VM quickly via root entries if accessible
            struct stat vm_file_st;
            if (stat("/System/Volumes/VM/sleepimage", &vm_file_st) == 0 && vm_file_st.st_blocks > 0) {
                out->vm_swap_bytes += (uint64_t)vm_file_st.st_blocks * 512ULL;
            }
            for (int i = 0; i < 16; i++) {
                char spath[64];
                snprintf(spath, sizeof(spath), "/System/Volumes/VM/swapfile%d", i);
                if (stat(spath, &vm_file_st) == 0 && vm_file_st.st_blocks > 0) {
                    out->vm_swap_bytes += (uint64_t)vm_file_st.st_blocks * 512ULL;
                } else if (i > 2) {
                    break;
                }
            }
        }
    }

    // Query CoreFoundation Volume UUID, Internal status, and APFS Purgeable Capacity
    CFURLRef url = CFURLCreateFromFileSystemRepresentation(
        kCFAllocatorDefault,
        (const UInt8 *)target_path,
        (CFIndex)strlen(target_path),
        true
    );
    if (url) {
        CFTypeRef val = NULL;
        if (CFURLCopyResourcePropertyForKey(url, kCFURLVolumeUUIDStringKey, &val, NULL) && val) {
            if (CFGetTypeID(val) == CFStringGetTypeID()) {
                char ubuf[64] = {0};
                if (CFStringGetCString((CFStringRef)val, ubuf, sizeof(ubuf), kCFStringEncodingUTF8)) {
                    strncpy(out->volume_uuid, ubuf, sizeof(out->volume_uuid) - 1);
                }
            }
            CFRelease(val);
            val = NULL;
        }
        if (CFURLCopyResourcePropertyForKey(url, kCFURLVolumeIsInternalKey, &val, NULL) && val) {
            if (CFGetTypeID(val) == CFBooleanGetTypeID()) {
                out->is_internal = CFBooleanGetValue((CFBooleanRef)val);
            }
            CFRelease(val);
            val = NULL;
        }
        if (CFURLCopyResourcePropertyForKey(url, kCFURLVolumeAvailableCapacityForImportantUsageKey, &val, NULL) && val) {
            if (CFGetTypeID(val) == CFNumberGetTypeID()) {
                int64_t imp = 0;
                if (CFNumberGetValue((CFNumberRef)val, kCFNumberSInt64Type, &imp) && imp > 0) {
                    out->important_avail_bytes = (uint64_t)imp;
                    if ((uint64_t)imp > out->raw_avail_bytes) {
                        out->purgeable_bytes = (uint64_t)imp - out->raw_avail_bytes;
                    }
                }
            }
            CFRelease(val);
            val = NULL;
        }
        CFRelease(url);
    }

    // Adaptive, system-load-aware worker count recommendation
    uint32_t ncpu = 8;
    size_t sz = sizeof(ncpu);
    (void)sysctlbyname("hw.ncpu", &ncpu, &sz, NULL, 0);
    if (ncpu < 2) ncpu = 2;

    double loads[3] = {0.0, 0.0, 0.0};
    (void)getloadavg(loads, 3);
    bool system_busy = (loads[0] > (double)ncpu * 0.55);

    if (!out->is_local || out->is_rotational) {
        out->recommended_threads = 2; // Avoid head thrashing / SMB roundtrip stalls
    } else if (out->is_internal && out->is_apfs) {
        // APFS container catalog lock sweet spot on Apple Silicon NVMe is 4..6 threads
        uint32_t ideal = ncpu >= 10 ? 6 : 4;
        out->recommended_threads = system_busy ? (ideal > 3 ? 4 : 3) : ideal;
    } else {
        // External USB / Thunderbolt SSD
        out->recommended_threads = system_busy ? 3 : 4;
    }

    return 0;
}

static inline bool bw_is_project_manifest_fast(const char *name, uint32_t len) {
    switch (len) {
        case 6:  return memcmp(name, "go.mod", 6) == 0;
        case 7:  return memcmp(name, "Podfile", 7) == 0 || memcmp(name, "pom.xml", 7) == 0;
        case 8:  return memcmp(name, "Makefile", 8) == 0;
        case 10: return memcmp(name, "Cargo.toml", 10) == 0;
        case 12: return memcmp(name, "package.json", 12) == 0 || memcmp(name, "build.gradle", 12) == 0;
        case 13: return memcmp(name, "Package.swift", 13) == 0;
        case 14: return memcmp(name, "pyproject.toml", 14) == 0 || memcmp(name, "CMakeLists.txt", 14) == 0;
        case 16: return memcmp(name, "requirements.txt", 16) == 0 || memcmp(name, "build.gradle.kts", 16) == 0;
        default:
            if (len > 10 && memcmp(name + len - 10, ".xcodeproj", 10) == 0) return true;
            if (len > 12 && memcmp(name + len - 12, ".xcworkspace", 12) == 0) return true;
            return false;
    }
}

#define BW_PACK2(a, b)             ((uint64_t)(a) | ((uint64_t)(b) << 8))
#define BW_PACK3(a, b, c)          (BW_PACK2(a, b) | ((uint64_t)(c) << 16))
#define BW_PACK4(a, b, c, d)       (BW_PACK3(a, b, c) | ((uint64_t)(d) << 24))
#define BW_PACK5(a, b, c, d, e)    (BW_PACK4(a, b, c, d) | ((uint64_t)(e) << 32))
#define BW_PACK6(a, b, c, d, e, f) (BW_PACK5(a, b, c, d, e) | ((uint64_t)(f) << 40))

static inline uint32_t bw_match_ext_lower(const char *ext, uint32_t elen) {
    if (elen == 0 || elen > 15) {
        return BW_EXT_OTHER;
    }
    if (elen <= 8) {
        uint64_t key = 0;
        for (uint32_t i = 0; i < elen; i++) {
            uint8_t c = (uint8_t)ext[i];
            if (c >= 'A' && c <= 'Z') c |= 0x20;
            key |= ((uint64_t)c) << (i * 8);
        }
        switch (elen) {
            case 1:
                switch (key) {
                    case 'o': case 'a': case 'd': return BW_EXT_BUILD;
                    case 'c': case 'h': case 'm': return BW_EXT_SOURCE;
                    default: return BW_EXT_OTHER;
                }
            case 2:
                switch (key) {
                    case BW_PACK2('s', 'o'): return BW_EXT_BUILD;
                    case BW_PACK2('g', 'z'): case BW_PACK2('x', 'z'): case BW_PACK2('7', 'z'): return BW_EXT_ARCHIVE;
                    case BW_PACK2('r', 's'): case BW_PACK2('t', 's'): case BW_PACK2('j', 's'):
                    case BW_PACK2('p', 'y'): case BW_PACK2('g', 'o'): case BW_PACK2('c', 'c'):
                    case BW_PACK2('m', 'm'): case BW_PACK2('k', 't'): case BW_PACK2('r', 'b'):
                    case BW_PACK2('c', 's'): case BW_PACK2('s', 'h'): return BW_EXT_SOURCE;
                    case BW_PACK2('m', 'd'): return BW_EXT_DOCUMENT;
                    case BW_PACK2('a', 'i'): return BW_EXT_MEDIA;
                    case BW_PACK2('p', 't'): case BW_PACK2('d', 'b'): return BW_EXT_WEIGHTS_DB;
                    default: return BW_EXT_OTHER;
                }
            case 3:
                switch (key) {
                    case BW_PACK3('p','y','c'): case BW_PACK3('p','y','o'): case BW_PACK3('d','e','x'):
                    case BW_PACK3('p','c','h'): case BW_PACK3('d','i','a'): case BW_PACK3('i','l','k'):
                    case BW_PACK3('p','d','b'): case BW_PACK3('o','b','j'): case BW_PACK3('m','a','p'):
                        return BW_EXT_BUILD;
                    case BW_PACK3('l','o','g'): case BW_PACK3('t','m','p'): case BW_PACK3('b','a','k'):
                    case BW_PACK3('o','l','d'): case BW_PACK3('s','w','p'): case BW_PACK3('i','p','s'):
                        return BW_EXT_CACHE_LOG;
                    case BW_PACK3('d','m','g'): case BW_PACK3('p','k','g'): case BW_PACK3('z','i','p'):
                    case BW_PACK3('t','a','r'): case BW_PACK3('t','g','z'): case BW_PACK3('b','z','2'):
                    case BW_PACK3('z','s','t'): case BW_PACK3('r','a','r'): case BW_PACK3('i','s','o'):
                    case BW_PACK3('x','i','p'):
                        return BW_EXT_ARCHIVE;
                    case BW_PACK3('t','s','x'): case BW_PACK3('j','s','x'): case BW_PACK3('m','j','s'):
                    case BW_PACK3('c','p','p'): case BW_PACK3('h','p','p'): case BW_PACK3('p','h','p'):
                    case BW_PACK3('z','i','g'): case BW_PACK3('l','u','a'): case BW_PACK3('z','s','h'):
                    case BW_PACK3('y','m','l'): case BW_PACK3('c','s','s'): case BW_PACK3('v','u','e'):
                        return BW_EXT_SOURCE;
                    case BW_PACK3('p','d','f'): case BW_PACK3('d','o','c'): case BW_PACK3('x','l','s'):
                    case BW_PACK3('p','p','t'): case BW_PACK3('k','e','y'): case BW_PACK3('t','x','t'):
                    case BW_PACK3('r','t','f'): case BW_PACK3('c','s','v'): case BW_PACK3('t','e','x'):
                        return BW_EXT_DOCUMENT;
                    case BW_PACK3('p','n','g'): case BW_PACK3('j','p','g'): case BW_PACK3('g','i','f'):
                    case BW_PACK3('s','v','g'): case BW_PACK3('i','c','o'): case BW_PACK3('b','m','p'):
                    case BW_PACK3('r','a','w'): case BW_PACK3('d','n','g'): case BW_PACK3('c','r','2'):
                    case BW_PACK3('m','p','4'): case BW_PACK3('m','o','v'): case BW_PACK3('m','k','v'):
                    case BW_PACK3('a','v','i'): case BW_PACK3('m','p','3'): case BW_PACK3('m','4','a'):
                    case BW_PACK3('a','a','c'): case BW_PACK3('w','a','v'): case BW_PACK3('o','g','g'):
                    case BW_PACK3('p','s','d'): case BW_PACK3('f','i','g'):
                        return BW_EXT_MEDIA;
                    case BW_PACK3('p','t','h'):
                        return BW_EXT_WEIGHTS_DB;
                    default:
                        return BW_EXT_OTHER;
                }
            case 4:
                switch (key) {
                    case BW_PACK4('r','l','i','b'): case BW_PACK4('w','a','s','m'):
                        return BW_EXT_BUILD;
                    case BW_PACK4('t','e','m','p'): case BW_PACK4('d','i','a','g'): case BW_PACK4('p','a','r','t'):
                        return BW_EXT_CACHE_LOG;
                    case BW_PACK4('i','p','s','w'):
                        return BW_EXT_ARCHIVE;
                    case BW_PACK4('j','a','v','a'): case BW_PACK4('t','o','m','l'): case BW_PACK4('y','a','m','l'):
                    case BW_PACK4('j','s','o','n'): case BW_PACK4('h','t','m','l'): case BW_PACK4('s','c','s','s'):
                        return BW_EXT_SOURCE;
                    case BW_PACK4('d','o','c','x'): case BW_PACK4('x','l','s','x'): case BW_PACK4('p','p','t','x'):
                    case BW_PACK4('e','p','u','b'):
                        return BW_EXT_DOCUMENT;
                    case BW_PACK4('j','p','e','g'): case BW_PACK4('w','e','b','p'): case BW_PACK4('h','e','i','c'):
                    case BW_PACK4('h','e','i','f'): case BW_PACK4('a','v','i','f'): case BW_PACK4('t','i','f','f'):
                    case BW_PACK4('w','e','b','m'): case BW_PACK4('f','l','a','c'):
                        return BW_EXT_MEDIA;
                    case BW_PACK4('g','g','u','f'): case BW_PACK4('o','n','n','x'): case BW_PACK4('c','k','p','t'):
                        return BW_EXT_WEIGHTS_DB;
                    default:
                        return BW_EXT_OTHER;
                }
            case 5:
                switch (key) {
                    case BW_PACK5('d','y','l','i','b'): case BW_PACK5('r','m','e','t','a'):
                    case BW_PACK5('c','l','a','s','s'):
                        return BW_EXT_BUILD;
                    case BW_PACK5('c','a','c','h','e'): case BW_PACK5('c','r','a','s','h'):
                        return BW_EXT_CACHE_LOG;
                    case BW_PACK5('s','w','i','f','t'):
                        return BW_EXT_SOURCE;
                    case BW_PACK5('p','a','g','e','s'):
                        return BW_EXT_DOCUMENT;
                    case BW_PACK5('b','l','e','n','d'):
                        return BW_EXT_MEDIA;
                    case BW_PACK5('r','e','a','l','m'):
                        return BW_EXT_WEIGHTS_DB;
                    default:
                        return BW_EXT_OTHER;
                }
            case 6:
                switch (key) {
                    case BW_PACK6('s','v','e','l','t','e'): return BW_EXT_SOURCE;
                    case BW_PACK6('s','k','e','t','c','h'): return BW_EXT_MEDIA;
                    case BW_PACK6('t','f','l','i','t','e'):
                    case BW_PACK6('s','q','l','i','t','e'): return BW_EXT_WEIGHTS_DB;
                    default: return BW_EXT_OTHER;
                }
            default:
                break;
        }
    }

    char low[16];
    for (uint32_t i = 0; i < elen; i++) {
        uint8_t c = (uint8_t)ext[i];
        low[i] = (char)((c >= 'A' && c <= 'Z') ? (c | 0x20) : c);
    }
    if (elen == 7) {
        if (memcmp(low, "numbers", 7) == 0) return BW_EXT_DOCUMENT;
        if (memcmp(low, "mlmodel", 7) == 0 || memcmp(low, "sqlite3", 7) == 0 || memcmp(low, "parquet", 7) == 0)
            return BW_EXT_WEIGHTS_DB;
    } else if (elen == 8) {
        if (memcmp(low, "swiftdoc", 8) == 0) return BW_EXT_BUILD;
        if (memcmp(low, "download", 8) == 0 || memcmp(low, "ds_store", 8) == 0) return BW_EXT_CACHE_LOG;
    } else if (elen == 10 && memcmp(low, "crdownload", 10) == 0) {
        return BW_EXT_CACHE_LOG;
    } else if (elen == 11) {
        if (memcmp(low, "swiftmodule", 11) == 0) return BW_EXT_BUILD;
        if (memcmp(low, "safetensors", 11) == 0) return BW_EXT_WEIGHTS_DB;
    } else if (elen == 15 && memcmp(low, "swiftsourceinfo", 15) == 0) {
        return BW_EXT_BUILD;
    }
    return BW_EXT_OTHER;
}

// ARM64 NEON SIMD last-dot finder & extension classifier (zero strlen, zero heap alloc)
static inline uint32_t bw_classify_filename_simd(const char *name, uint32_t slen) {
    if (slen == 0) {
        return BW_EXT_OTHER;
    }
    if (slen == 9 && (name[0] == '.') &&
        ((name[1] | 0x20) == 'd') && ((name[2] | 0x20) == 's') && name[3] == '_' &&
        ((name[4] | 0x20) == 's') && ((name[5] | 0x20) == 't')) {
        return BW_EXT_CACHE_LOG; // .DS_Store
    }
    if (slen >= 7 &&
        name[slen - 7] == '.' && ((name[slen - 6] | 0x20) == 'l') &&
        ((name[slen - 5] | 0x20) == 'o') && ((name[slen - 4] | 0x20) == 'g') &&
        name[slen - 3] == '.' && ((name[slen - 2] | 0x20) == 'g') &&
        ((name[slen - 1] | 0x20) == 'z')) {
        return BW_EXT_CACHE_LOG; // *.log.gz
    }

#ifdef __aarch64__
    // name sits >= 60 bytes after the beginning of attr_buf, so reading 16 bytes ending at name + slen is always valid!
    const uint8_t *end16 = (const uint8_t *)(name + slen - 16);
    uint8x16_t chars = vld1q_u8(end16);
    uint8x16_t eq_dot = vceqq_u8(chars, vdupq_n_u8('.'));
    uint8x8_t nibbles = vshrn_n_u16(vreinterpretq_u16_u8(eq_dot), 4);
    uint64_t mask = vget_lane_u64(vreinterpret_u64_u8(nibbles), 0);

    if (slen < 16) {
        uint32_t drop_bits = (16U - slen) * 4U;
        mask &= (~0ULL) << drop_bits;
    }
    if (mask == 0) {
        return BW_EXT_OTHER;
    }
    uint32_t dot_idx_in_16 = 15U - ((uint32_t)__builtin_clzll(mask) >> 2);
    uint32_t first_char_in_16 = slen < 16 ? (16U - slen) : 0U;
    if (dot_idx_in_16 <= first_char_in_16) {
        return BW_EXT_OTHER; // Leading dotfile without secondary extension
    }
    uint32_t ext_len = 15U - dot_idx_in_16;
    const char *ext_ptr = (const char *)end16 + dot_idx_in_16 + 1;
    return bw_match_ext_lower(ext_ptr, ext_len);
#else
    uint32_t limit = slen < 16 ? slen : 16;
    for (uint32_t off = 1; off < limit; off++) {
        uint32_t idx = slen - 1 - off;
        if (name[idx] == '.') {
            if (idx == 0) return BW_EXT_OTHER;
            return bw_match_ext_lower(name + idx + 1, off);
        }
    }
    return BW_EXT_OTHER;
#endif
}

// Ultra-fast single-directory scanner using openat + thread-local buffer + FSOPT_PACK_INVAL_ATTRS + NEON batching.
// If keep_fd_open != 0, returns the open dirfd (>= 0) so the caller can openat() immediate children;
// otherwise closes dirfd before returning 0 (or -1 on error).
int bw_scan_dir_fast_batch(
    int parent_fd,
    const char *path_or_relname,
    char *thread_buf,
    size_t thread_buf_size,
    int32_t root_dev,
    int32_t apfs_data_dev,
    bool is_slash_root,
    uint16_t depth,
    int64_t cutoff_90d,
    int64_t cutoff_180d,
    uint64_t min_large_file_bytes,
    int keep_fd_open,
    bw_dir_batch_summary_t *out_summary,
    void *cb_ctx,
    bw_subdir_emit_cb subdir_cb,
    bw_large_file_emit_cb large_file_cb,
    bw_dedup_check_cb dedup_cb
) {
    memset(out_summary, 0, sizeof(*out_summary));
    int dirfd = bw_openat_dir_readonly(parent_fd, path_or_relname);
    if (dirfd < 0) {
        if (errno == EACCES || errno == EPERM) {
            out_summary->permission_denied = 1;
        }
        return -1;
    }

    struct attrlist al;
    memset(&al, 0, sizeof(al));
    al.bitmapcount = ATTR_BIT_MAP_COUNT;
    al.commonattr  = ATTR_CMN_RETURNED_ATTRS |
                     ATTR_CMN_NAME |
                     ATTR_CMN_ERROR |
                     ATTR_CMN_DEVID |
                     ATTR_CMN_OBJTYPE |
                     ATTR_CMN_MODTIME |
                     ATTR_CMN_FLAGS |
                     ATTR_CMN_FILEID;
    al.dirattr     = ATTR_DIR_ENTRYCOUNT | ATTR_DIR_MOUNTSTATUS;
    al.fileattr    = ATTR_FILE_LINKCOUNT | ATTR_FILE_ALLOCSIZE;
    al.forkattr    = ATTR_CMNEXT_CLONEID | ATTR_CMNEXT_EXT_FLAGS;

    const uint32_t opts = FSOPT_ATTR_CMN_EXTENDED | FSOPT_PACK_INVAL_ATTRS | FSOPT_NOINMEMUPDATE;

    // Micro-batch arrays for NEON SIMD 2-lane 64-bit reductions across regular unshared files
    uint64_t batch_bytes[64];
    int64_t  batch_mtimes[64];
    uint32_t batch_cnt = 0;

    uint64_t total_own_bytes = 0;
    uint64_t total_small_bytes = 0;
    uint64_t max_file_bytes = 0;
    uint64_t stale_90_bytes = 0;
    uint64_t stale_180_bytes = 0;
    int64_t  latest_mtime = 0;

#ifdef __aarch64__
    uint64x2_t v_total_bytes = vdupq_n_u64(0);
    uint64x2_t v_max_bytes   = vdupq_n_u64(0);
    uint64x2_t v_stale90     = vdupq_n_u64(0);
    uint64x2_t v_stale180    = vdupq_n_u64(0);
    int64x2_t  v_max_mtime   = vdupq_n_s64(0);
    const int64x2_t v_cut90  = vdupq_n_s64(cutoff_90d);
    const int64x2_t v_cut180 = vdupq_n_s64(cutoff_180d);
    const int64x2_t v_zero   = vdupq_n_s64(0);
#endif

    for (;;) {
        int retcount = getattrlistbulk(dirfd, &al, thread_buf, thread_buf_size, opts);
        if (retcount <= 0) {
            if (retcount < 0 && (errno == EACCES || errno == EPERM)) {
                out_summary->permission_denied = 1;
            }
            break;
        }

        const char *entry_ptr = thread_buf;
        for (int i = 0; i < retcount; i++) {
            const bw_cmn_hdr_t *hdr = (const bw_cmn_hdr_t *)entry_ptr;
            uint32_t rec_len = hdr->length;
            if (rec_len == 0) {
                break;
            }
            entry_ptr += rec_len;

            if (hdr->err != 0) {
                if (hdr->err == EACCES || hdr->err == EPERM) {
                    out_summary->permission_denied = 1;
                }
                continue;
            }

            const char *name = ((const char *)&hdr->name_ref) + hdr->name_ref.attr_dataoffset;
            uint32_t raw_len = hdr->name_ref.attr_length;
            uint32_t slen = (raw_len > 0 && name[raw_len - 1] == '\0') ? (raw_len - 1) : raw_len;
            if (slen == 0 || (name[0] == '.' && (slen == 1 || (slen == 2 && name[1] == '.')))) {
                continue;
            }

            if (slen == 4 && memcmp(name, ".git", 4) == 0) {
                out_summary->has_git_repo = 1;
            } else if (bw_is_project_manifest_fast(name, slen)) {
                out_summary->has_project_manifest = 1;
            }

            if (hdr->obj_type == VREG) {
                const bw_file_tail_t *ftail = (const bw_file_tail_t *)(hdr + 1);
                uint64_t alloc_bytes = ftail->file_allocsize > 0 ? (uint64_t)ftail->file_allocsize : 0ULL;
                int64_t  mtime = (int64_t)hdr->mtime.tv_sec;
                uint32_t ext_flags = ftail->ext_flags;

                if ((hdr->flags & SF_DATALESS) != 0 && alloc_bytes == 0) {
                    out_summary->dataless_stub_count++;
                }

                // Deduplicate POSIX hardlinks (nlink > 1) AND APFS copy-on-write clones (EF_MAY_SHARE_BLOCKS)
                bool is_clone = (ext_flags & EF_MAY_SHARE_BLOCKS) != 0 && ftail->clone_id != 0;
                bool is_hardlink = ftail->file_nlink > 1;
                if ((is_clone || is_hardlink) && dedup_cb != NULL) {
                    uint64_t key = is_clone ? ftail->clone_id : hdr->file_id;
                    if (!dedup_cb(cb_ctx, (int32_t)hdr->dev, key, is_clone)) {
                        out_summary->shared_dedup_bytes += alloc_bytes;
                        continue;
                    }
                }

                if ((ext_flags & EF_IS_PURGEABLE) != 0) {
                    out_summary->purgeable_bytes += alloc_bytes;
                }

                uint32_t bucket = bw_classify_filename_simd(name, slen);
                out_summary->bucket_bytes[bucket] += alloc_bytes;
                out_summary->bucket_counts[bucket] += 1;
                out_summary->own_file_count += 1;

                batch_bytes[batch_cnt]  = alloc_bytes;
                batch_mtimes[batch_cnt] = mtime;
                batch_cnt++;

                if (batch_cnt == 64) {
#ifdef __aarch64__
                    for (uint32_t k = 0; k < 64; k += 2) {
                        uint64x2_t vb = vld1q_u64(&batch_bytes[k]);
                        int64x2_t  vm = vld1q_s64(&batch_mtimes[k]);
                        v_total_bytes = vaddq_u64(v_total_bytes, vb);
                        v_max_bytes   = vbslq_u64(vcgtq_u64(vb, v_max_bytes), vb, v_max_bytes);
                        v_max_mtime   = vbslq_s64(vcgtq_s64(vm, v_max_mtime), vm, v_max_mtime);

                        uint64x2_t pos_m   = vcgtq_s64(vm, v_zero);
                        uint64x2_t m_st90  = vandq_u64(pos_m, vcgtq_s64(v_cut90, vm));
                        uint64x2_t m_st180 = vandq_u64(pos_m, vcgtq_s64(v_cut180, vm));
                        v_stale90  = vaddq_u64(v_stale90, vandq_u64(vb, m_st90));
                        v_stale180 = vaddq_u64(v_stale180, vandq_u64(vb, m_st180));
                    }
#else
                    for (uint32_t k = 0; k < 64; k++) {
                        uint64_t b = batch_bytes[k];
                        int64_t  m = batch_mtimes[k];
                        total_own_bytes += b;
                        if (b > max_file_bytes) max_file_bytes = b;
                        if (m > latest_mtime) latest_mtime = m;
                        if (m > 0 && m < cutoff_90d) {
                            stale_90_bytes += b;
                            if (m < cutoff_180d) stale_180_bytes += b;
                        }
                    }
#endif
                    batch_cnt = 0;
                }

                if (alloc_bytes >= min_large_file_bytes && large_file_cb != NULL) {
                    uint32_t flags_info = (is_clone ? 1U : 0U) | (((ext_flags & EF_IS_PURGEABLE) != 0) ? 2U : 0U);
                    large_file_cb(cb_ctx, name, slen, alloc_bytes, mtime, bucket, flags_info);
                } else {
                    total_small_bytes += alloc_bytes;
                    out_summary->own_small_count += 1;
                }
            } else if (hdr->obj_type == VDIR) {
                const bw_dir_tail_t *dtail = (const bw_dir_tail_t *)(hdr + 1);
                int32_t cdev = (int32_t)hdr->dev;

                // Fast skip macOS virtual & metadata directories directly on raw bytes (zero heap alloc!)
                if (name[0] == '.') {
                    if ((slen == 15 && memcmp(name, ".Spotlight-V100", 15) == 0) ||
                        (slen == 10 && memcmp(name, ".fseventsd", 10) == 0) ||
                        (slen == 23 && memcmp(name, ".DocumentRevisions-V100", 23) == 0) ||
                        (slen == 15 && memcmp(name, ".TemporaryItems", 15) == 0)) {
                        continue;
                    }
                }
                if (is_slash_root && depth == 0) {
                    if ((slen == 3 && memcmp(name, "dev", 3) == 0) ||
                        (slen == 3 && memcmp(name, "net", 3) == 0) ||
                        (slen == 4 && memcmp(name, "home", 4) == 0) ||
                        (slen == 5 && memcmp(name, "cores", 5) == 0) ||
                        (slen == 7 && memcmp(name, "Volumes", 7) == 0)) {
                        continue;
                    }
                }
                if (is_slash_root && depth == 1 && slen == 7 && memcmp(name, "Volumes", 7) == 0) {
                    // /System/Volumes (Data firmlink duplicate, Preboot, VM, Recovery)
                    continue;
                }

                // Never trigger autofs network mounts!
                if ((dtail->dir_mntstatus & DIR_MNTSTATUS_TRIGGER) != 0) {
                    continue;
                }

                // Strict device / APFS Volume Group boundary check:
                // Allows System -> Data firmlinks when scanning "/", blocks CoreSimulator DMGs, FUSE, external mounts!
                bool allowed_dev = (cdev == root_dev) ||
                                   (is_slash_root && apfs_data_dev != -1 && cdev == apfs_data_dev);
                if (!allowed_dev) {
                    continue;
                }
                if ((dtail->dir_mntstatus & DIR_MNTSTATUS_MNTPOINT) != 0 && (hdr->flags & SF_FIRMLINK) == 0) {
                    // Mounted sub-filesystem that is NOT an APFS firmlink
                    if (!is_slash_root || cdev != apfs_data_dev) {
                        continue;
                    }
                }

                // APFS zero-syscall empty directory short-circuit!
                bool has_valid_entrycount = (hdr->returned.dirattr & ATTR_DIR_ENTRYCOUNT) != 0;
                if (has_valid_entrycount && dtail->dir_entrycount == 0) {
                    out_summary->empty_subdirs_count += 1;
                    if ((int64_t)hdr->mtime.tv_sec > latest_mtime) {
                        latest_mtime = (int64_t)hdr->mtime.tv_sec;
                    }
                    continue;
                }

                if (subdir_cb != NULL) {
                    subdir_cb(
                        cb_ctx,
                        name,
                        slen,
                        cdev,
                        has_valid_entrycount ? dtail->dir_entrycount : 1U,
                        hdr->flags
                    );
                }
            }
        }
    }

#ifdef __aarch64__
    // Drain even pairs with NEON, then final odd element if any
    uint32_t vec_end = batch_cnt & ~1U;
    for (uint32_t k = 0; k < vec_end; k += 2) {
        uint64x2_t vb = vld1q_u64(&batch_bytes[k]);
        int64x2_t  vm = vld1q_s64(&batch_mtimes[k]);
        v_total_bytes = vaddq_u64(v_total_bytes, vb);
        v_max_bytes   = vbslq_u64(vcgtq_u64(vb, v_max_bytes), vb, v_max_bytes);
        v_max_mtime   = vbslq_s64(vcgtq_s64(vm, v_max_mtime), vm, v_max_mtime);

        uint64x2_t pos_m   = vcgtq_s64(vm, v_zero);
        uint64x2_t m_st90  = vandq_u64(pos_m, vcgtq_s64(v_cut90, vm));
        uint64x2_t m_st180 = vandq_u64(pos_m, vcgtq_s64(v_cut180, vm));
        v_stale90  = vaddq_u64(v_stale90, vandq_u64(vb, m_st90));
        v_stale180 = vaddq_u64(v_stale180, vandq_u64(vb, m_st180));
    }
    total_own_bytes += vgetq_lane_u64(v_total_bytes, 0) + vgetq_lane_u64(v_total_bytes, 1);
    uint64_t m0 = vgetq_lane_u64(v_max_bytes, 0), m1 = vgetq_lane_u64(v_max_bytes, 1);
    max_file_bytes = m0 > m1 ? m0 : m1;
    int64_t t0 = vgetq_lane_s64(v_max_mtime, 0), t1 = vgetq_lane_s64(v_max_mtime, 1);
    int64_t tmax = t0 > t1 ? t0 : t1;
    if (tmax > latest_mtime) latest_mtime = tmax;
    stale_90_bytes  += vgetq_lane_u64(v_stale90, 0) + vgetq_lane_u64(v_stale90, 1);
    stale_180_bytes += vgetq_lane_u64(v_stale180, 0) + vgetq_lane_u64(v_stale180, 1);

    if (batch_cnt & 1U) {
        uint64_t b = batch_bytes[vec_end];
        int64_t  m = batch_mtimes[vec_end];
        total_own_bytes += b;
        if (b > max_file_bytes) max_file_bytes = b;
        if (m > latest_mtime) latest_mtime = m;
        if (m > 0 && m < cutoff_90d) {
            stale_90_bytes += b;
            if (m < cutoff_180d) stale_180_bytes += b;
        }
    }
#else
    for (uint32_t k = 0; k < batch_cnt; k++) {
        uint64_t b = batch_bytes[k];
        int64_t  m = batch_mtimes[k];
        total_own_bytes += b;
        if (b > max_file_bytes) max_file_bytes = b;
        if (m > latest_mtime) latest_mtime = m;
        if (m > 0 && m < cutoff_90d) {
            stale_90_bytes += b;
            if (m < cutoff_180d) stale_180_bytes += b;
        }
    }
#endif

    out_summary->own_total_bytes = total_own_bytes;
    out_summary->own_small_bytes = total_small_bytes;
    out_summary->max_single_file_bytes = max_file_bytes;
    out_summary->stale_90d_bytes = stale_90_bytes;
    out_summary->stale_180d_bytes = stale_180_bytes;
    out_summary->latest_mtime = latest_mtime;

    if (keep_fd_open) {
        return dirfd;
    }
    close(dirfd);
    return 0;
}

// MARK: - macOS FSEvents Persistent Journal Incremental Dirty-Directory Replay

uint64_t bw_fsevents_current_id(void) {
    return (uint64_t)FSEventsGetCurrentEventId();
}

typedef void (*bw_fsevent_dirty_cb)(
    void *ctx,
    const char *dir_path,
    int must_rescan_subdirs,
    int history_wrapped_or_root_changed
);

typedef struct {
    void *user_ctx;
    bw_fsevent_dirty_cb cb;
    dispatch_semaphore_t done_sem;
    bool finished;
} bw_fsevent_replay_ctx_t;

static void bw_on_fsevent_replay(
    ConstFSEventStreamRef streamRef,
    void *clientCallBackInfo,
    size_t numEvents,
    void *eventPaths,
    const FSEventStreamEventFlags eventFlags[],
    const FSEventStreamEventId eventIds[]
) {
    (void)streamRef;
    (void)eventIds;
    bw_fsevent_replay_ctx_t *rctx = (bw_fsevent_replay_ctx_t *)clientCallBackInfo;
    if (!rctx || rctx->finished) {
        return;
    }
    char **paths = (char **)eventPaths;
    for (size_t i = 0; i < numEvents; i++) {
        FSEventStreamEventFlags fl = eventFlags[i];
        if ((fl & kFSEventStreamEventFlagHistoryDone) != 0) {
            rctx->finished = true;
            dispatch_semaphore_signal(rctx->done_sem);
            return;
        }
        int wrapped = ((fl & (kFSEventStreamEventFlagEventIdsWrapped | kFSEventStreamEventFlagRootChanged)) != 0) ? 1 : 0;
        int must_sub = ((fl & kFSEventStreamEventFlagMustScanSubDirs) != 0) ? 1 : 0;
        if (paths[i] && rctx->cb) {
            rctx->cb(rctx->user_ctx, paths[i], must_sub, wrapped);
        }
    }
}

// Replays historical directory-level FSEvents from `since_event_id` up to `now` in ~5-30ms.
// Returns 0 on complete replay, -1 on failure/timeout.
int bw_fsevents_replay_since(
    const char *root_path,
    uint64_t since_event_id,
    void *user_ctx,
    bw_fsevent_dirty_cb cb
) {
    if (!root_path || since_event_id == 0 || since_event_id == kFSEventStreamEventIdSinceNow) {
        return -1;
    }

    CFStringRef cf_root = CFStringCreateWithCString(kCFAllocatorDefault, root_path, kCFStringEncodingUTF8);
    if (!cf_root) {
        return -1;
    }
    CFArrayRef paths_to_watch = CFArrayCreate(kCFAllocatorDefault, (const void **)&cf_root, 1, &kCFTypeArrayCallBacks);
    CFRelease(cf_root);
    if (!paths_to_watch) {
        return -1;
    }

    bw_fsevent_replay_ctx_t rctx;
    rctx.user_ctx = user_ctx;
    rctx.cb = cb;
    rctx.done_sem = dispatch_semaphore_create(0);
    rctx.finished = false;

    FSEventStreamContext sctx;
    memset(&sctx, 0, sizeof(sctx));
    sctx.info = &rctx;

    FSEventStreamRef stream = FSEventStreamCreate(
        kCFAllocatorDefault,
        &bw_on_fsevent_replay,
        &sctx,
        paths_to_watch,
        (FSEventStreamEventId)since_event_id,
        0.0,
        kFSEventStreamCreateFlagNoDefer
    );
    CFRelease(paths_to_watch);
    if (!stream) {
        return -1;
    }

    dispatch_queue_attr_t qattr = dispatch_queue_attr_make_with_qos_class(DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INITIATED, 0);
    dispatch_queue_t queue = dispatch_queue_create("com.byteward.fsevents.replay", qattr);
    FSEventStreamSetDispatchQueue(stream, queue);

    if (!FSEventStreamStart(stream)) {
        FSEventStreamInvalidate(stream);
        FSEventStreamRelease(stream);
        return -1;
    }

    // Wait at most 1.5s for kernel historical journal replay barrier
    long waited = dispatch_semaphore_wait(
        rctx.done_sem,
        dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1500ULL * NSEC_PER_MSEC))
    );

    FSEventStreamStop(stream);
    FSEventStreamInvalidate(stream);
    FSEventStreamRelease(stream);

    return (waited == 0 && rctx.finished) ? 0 : -1;
}

// MARK: - Legacy Entry Callback Support (used by targeted cache sub-scans)

typedef void (*bw_dir_entry_cb)(
    void *ctx,
    const char *name,
    uint32_t obj_type,
    int32_t dev,
    uint64_t ino,
    uint32_t nlink,
    uint64_t alloc_bytes,
    int64_t mtime_sec
);

int bw_scan_dir_entries_bulk_with_buf(
    const char *dir_path,
    char *attrBuf,
    size_t buf_size,
    void *ctx,
    bw_dir_entry_cb cb
) {
    int dirfd = open(dir_path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (dirfd < 0) {
        return -1;
    }

    struct attrlist attrList;
    memset(&attrList, 0, sizeof(attrList));
    attrList.bitmapcount = ATTR_BIT_MAP_COUNT;
    attrList.commonattr = ATTR_CMN_RETURNED_ATTRS |
                          ATTR_CMN_NAME |
                          ATTR_CMN_ERROR |
                          ATTR_CMN_DEVID |
                          ATTR_CMN_OBJTYPE |
                          ATTR_CMN_MODTIME |
                          ATTR_CMN_FLAGS |
                          ATTR_CMN_FILEID;
    attrList.dirattr = ATTR_DIR_ENTRYCOUNT | ATTR_DIR_MOUNTSTATUS;
    attrList.fileattr = ATTR_FILE_LINKCOUNT | ATTR_FILE_ALLOCSIZE;
    attrList.forkattr = ATTR_CMNEXT_CLONEID | ATTR_CMNEXT_EXT_FLAGS;

    const uint32_t opts = FSOPT_ATTR_CMN_EXTENDED | FSOPT_PACK_INVAL_ATTRS | FSOPT_NOINMEMUPDATE;

    for (;;) {
        int retcount = getattrlistbulk(dirfd, &attrList, attrBuf, buf_size, opts);
        if (retcount <= 0) {
            break;
        }

        const char *entry_start = attrBuf;
        for (int i = 0; i < retcount; i++) {
            const bw_cmn_hdr_t *hdr = (const bw_cmn_hdr_t *)entry_start;
            if (hdr->length == 0) {
                break;
            }
            entry_start += hdr->length;
            if (hdr->err != 0) {
                continue;
            }

            const char *name = ((const char *)&hdr->name_ref) + hdr->name_ref.attr_dataoffset;
            if (hdr->obj_type == VREG) {
                const bw_file_tail_t *ft = (const bw_file_tail_t *)(hdr + 1);
                cb(
                    ctx,
                    name,
                    1,
                    (int32_t)hdr->dev,
                    hdr->file_id,
                    ft->file_nlink,
                    ft->file_allocsize > 0 ? (uint64_t)ft->file_allocsize : 0ULL,
                    (int64_t)hdr->mtime.tv_sec
                );
            } else if (hdr->obj_type == VDIR) {
                const bw_dir_tail_t *dt = (const bw_dir_tail_t *)(hdr + 1);
                if ((dt->dir_mntstatus & DIR_MNTSTATUS_TRIGGER) != 0) {
                    continue;
                }
                if ((hdr->returned.dirattr & ATTR_DIR_ENTRYCOUNT) != 0 && dt->dir_entrycount == 0) {
                    continue;
                }
                cb(ctx, name, 2, (int32_t)hdr->dev, hdr->file_id, 1, 0ULL, (int64_t)hdr->mtime.tv_sec);
            }
        }
    }

    close(dirfd);
    return 0;
}

int bw_scan_dir_entries_bulk(const char *dir_path, void *ctx, bw_dir_entry_cb cb) {
    char stack_buf[65536 + 64];
    return bw_scan_dir_entries_bulk_with_buf(dir_path, stack_buf, 65536, ctx, cb);
}
