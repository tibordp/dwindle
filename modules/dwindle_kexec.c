// SPDX-License-Identifier: GPL-2.0
/*
 * Boots another kernel from this one, which was built without kexec.
 *
 * It's arch/arm/kernel/machine_kexec.c, with only the parts of kernel/kexec.c it needs,
 * and relocate_kernel.S from the same tree. Symbols that aren't exported are found with
 * kallsyms_lookup_name.
 *
 * Built two ways. For the Paperwhite 3's 3.0, which boots with ATAGs, they're made again here
 * from the tags the bootloader gave this kernel, Lab126's own included, as nothing kept them.
 * With DWINDLE_KEXEC_DT, for the Kindle basic 10th generation's 4.1, which boots with a device
 * tree, dwindle writes the tree itself, from the one this kernel has, and it's passed as is.
 *
 * /dev/dwindle-kexec, for root alone: LOAD takes a zImage, the command line and where RAM is
 * (LOAD_DT a zImage, a flattened device tree and where RAM is), and EXEC boots it, and doesn't
 * come back.
 */

#include <linux/capability.h>
#include <linux/fs.h>
#include <linux/gfp.h>
#include <linux/io.h>
#include <linux/kallsyms.h>
#include <linux/miscdevice.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include <asm/cacheflush.h>
#include <asm/outercache.h>
#include <asm/setup.h>
#ifndef DWINDLE_KEXEC_DT
#include <asm/system.h>

/* Exported, but in no header. */
extern unsigned int __machine_arch_type;
extern unsigned int ddr_mfgid;
#endif

/* The variables relocate_kernel.S has beside its code, copied along with it. */
extern const unsigned char relocate_new_kernel[];
extern const unsigned int relocate_new_kernel_size;
extern unsigned long kexec_start_address;
extern unsigned long kexec_indirection_page;
extern unsigned long kexec_mach_type;
extern unsigned long kexec_boot_atags;

/* Where in RAM, from its start, the ATAGs and the zImage go, as ARM's kexec has it. */
#define ATAGS_OFFSET 0x1000
#define ZIMAGE_OFFSET 0x8000
#define MOST_IMAGE (16 << 20)
/*
 * Where the device tree goes: 128 MiB in, clear of the kernel as it decompresses itself and
 * of what the Kindle basic 10th generation reserves near the top of RAM.
 */
#define DTB_OFFSET 0x08000000
#define MOST_DTB (1 << 20)

/* Each word of an indirection page, as relocate_kernel.S reads them. */
#define IND_DESTINATION 0x1
#define IND_INDIRECTION 0x2
#define IND_DONE 0x4
#define IND_SOURCE 0x8

struct dwindle_kexec_load {
	__u32 image;
	__u32 image_size;
	__u32 cmdline;
	__u32 cmdline_size;
	__u32 mem_start;
	__u32 mem_size;
};

struct dwindle_kexec_load_dt {
	__u32 image;
	__u32 image_size;
	__u32 dtb;
	__u32 dtb_size;
	__u32 mem_start;
	__u32 mem_size;
};

#define LOAD _IOW('K', 0, struct dwindle_kexec_load)
#define EXEC _IO('K', 1)
#define LOAD_DT _IOW('K', 2, struct dwindle_kexec_load_dt)

#ifndef DWINDLE_KEXEC_DT
static void (*setup_mm_for_reboot_fn)(char mode);
static void (*cpu_proc_fin_fn)(void);
static void (*cpu_reset_fn)(unsigned long addr);
#else
static void (*soft_restart_fn)(unsigned long addr);
#endif
static void (*kernel_restart_prepare_fn)(char *cmd);

static DEFINE_MUTEX(lock);

/*
 * Says how far it got, in a log that outlives a reset: Lab126's kernel keeps it at a fixed
 * place in RAM and shows the last boot's in /proc/printkbuf. Log text still in a cache when the
 * watchdog resets never gets there, so it's flushed out each time, L2 too while it's on.
 */
#define mark(fmt, ...) do { \
	unsigned long irqs; \
	printk(KERN_EMERG "dwindle_kexec: " fmt "\n", ##__VA_ARGS__); \
	flush_cache_all(); \
	/* 4.1's L2C-210 flush has interrupts off, or it's a BUG. */ \
	local_irq_save(irqs); \
	outer_flush_all(); \
	local_irq_restore(irqs); \
} while (0)
#define mark_l1(fmt, ...) do { \
	printk(KERN_EMERG "dwindle_kexec: " fmt "\n", ##__VA_ARGS__); \
	flush_cache_all(); \
} while (0)

static unsigned int pages_held;

/* The loaded image: every page it holds, the first indirection page, and where it starts. */
static LIST_HEAD(held);
static unsigned long first_indirection;
static unsigned long mem_start;
static bool loaded;

/* Where the loaded image goes, which no page holding it may be in: the zImage, and the tree. */
static unsigned long avoid_from, avoid_to;
static unsigned long avoid_dtb_from, avoid_dtb_to;

static void let_go(void)
{
	struct page *page, *next;

	list_for_each_entry_safe(page, next, &held, lru) {
		list_del(&page->lru);
		__free_page(page);
	}
	loaded = false;
	first_indirection = 0;
	pages_held = 0;
}

/* A page, kept, that isn't where anything is going to be copied. */
static struct page *a_page(struct list_head *refused)
{
	for (;;) {
		struct page *page = alloc_page(GFP_KERNEL | __GFP_ZERO);
		unsigned long at;

		if (!page)
			return NULL;
		at = page_to_pfn(page) << PAGE_SHIFT;
		if ((at + PAGE_SIZE > avoid_from && at < avoid_to) || (at + PAGE_SIZE > avoid_dtb_from && at < avoid_dtb_to)) {
			list_add(&page->lru, refused);
			continue;
		}
		list_add(&page->lru, &held);
		pages_held++;
		return page;
	}
}

/* Writes the indirection list as it goes, a page of it at a time. */
struct entries {
	struct list_head *refused;
	u32 *page;
	unsigned int used;
};

static int add(struct entries *e, unsigned long entry)
{
	if (!e->page || e->used == PAGE_SIZE / 4 - 1) {
		struct page *next = a_page(e->refused);
		unsigned long at;

		if (!next)
			return -ENOMEM;
		at = page_to_pfn(next) << PAGE_SHIFT;
		if (e->page)
			e->page[e->used] = at | IND_INDIRECTION;
		else
			first_indirection = at;
		e->page = page_address(next);
		e->used = 0;
	}
	e->page[e->used++] = entry;
	return 0;
}

/* `size` bytes from `from` to `to` in RAM, which is page aligned. */
static int add_segment(struct entries *e, unsigned long to, const void *from, size_t size, bool user)
{
	size_t done;
	int error = add(e, to | IND_DESTINATION);

	for (done = 0; !error && done < size; done += PAGE_SIZE) {
		struct page *page = a_page(e->refused);
		size_t length = min_t(size_t, PAGE_SIZE, size - done);

		if (!page)
			return -ENOMEM;
		if (user) {
			if (copy_from_user(page_address(page), (const void __user *)from + done, length))
				return -EFAULT;
		} else {
			memcpy(page_address(page), from + done, length);
		}
		error = add(e, (page_to_pfn(page) << PAGE_SHIFT) | IND_SOURCE);
	}
	return error;
}

#ifndef DWINDLE_KEXEC_DT
static struct tag *next_tag(struct tag *t, u32 kind, size_t words)
{
	t->hdr.tag = kind;
	t->hdr.size = words;
	return t;
}

/* The ATAGs the bootloader gave this kernel, as it would give the next. */
static size_t make_atags(void *into, const char *cmdline, size_t cmdline_size, u32 start, u32 size)
{
	struct tag *t = into;

	next_tag(t, ATAG_CORE, tag_size(tag_core));
	t->u.core.flags = 1;
	t->u.core.pagesize = PAGE_SIZE;
	t->u.core.rootdev = 0;
	t = tag_next(t);

	next_tag(t, ATAG_MEM, tag_size(tag_mem32));
	t->u.mem.start = start;
	t->u.mem.size = size;
	t = tag_next(t);

	next_tag(t, ATAG_SERIAL, tag_size(tag_serialnr));
	t->u.serialnr.low = system_serial_low;
	t->u.serialnr.high = system_serial_high;
	t = tag_next(t);

	next_tag(t, ATAG_REVISION, tag_size(tag_revision));
	t->u.revision.rev = system_rev;
	t = tag_next(t);

	next_tag(t, ATAG_SERIAL16, tag_size(tag_id16));
	memcpy(t->u.id16.data, system_serial16, SERIAL16_SIZE);
	t = tag_next(t);

	next_tag(t, ATAG_REVISION16, tag_size(tag_id16));
	memcpy(t->u.id16.data, system_rev16, REVISION16_SIZE);
	t = tag_next(t);

	next_tag(t, ATAG_POST, tag_size(tag_post));
	t->u.post.failure = system_post;
	t = tag_next(t);

	next_tag(t, ATAG_MACADDR, tag_size(tag_macaddr));
	memcpy(t->u.macaddr.address, system_mac_addr, MAC_ADDR_SIZE);
	memcpy(t->u.macaddr.secret, system_mac_sec, MAC_SEC_SIZE);
	t = tag_next(t);

	next_tag(t, ATAG_BTMACADDR, tag_size(tag_btmacaddr));
	memcpy(t->u.btmacaddr.address, system_btmac_addr, MAC_ADDR_SIZE);
	t = tag_next(t);

	next_tag(t, ATAG_BOOTMODE, tag_size(tag_bootmode));
	memcpy(t->u.bootmode.boot, system_bootmode, BOOTMODE_SIZE);
	memcpy(t->u.bootmode.post, system_postmode, BOOTMODE_SIZE);
	t = tag_next(t);

	next_tag(t, ATAG_DDRMFGID, tag_size(tag_ddrmfgid));
	t->u.ddrmfgid.mfgid = ddr_mfgid;
	t = tag_next(t);

	next_tag(t, ATAG_CMDLINE, (sizeof(struct tag_header) + cmdline_size + 1 + 3) >> 2);
	memcpy(t->u.cmdline.cmdline, cmdline, cmdline_size);
	t->u.cmdline.cmdline[cmdline_size] = '\0';
	t = tag_next(t);

	next_tag(t, ATAG_NONE, 0);
	return (void *)t + sizeof(struct tag_header) - into;
}

static long load(const struct dwindle_kexec_load *a)
{
	LIST_HEAD(refused);
	struct entries e = { .refused = &refused };
	struct page *page, *next;
	char *cmdline;
	void *atags;
	size_t atags_size;
	long error;

	if (!a->image_size || a->image_size > MOST_IMAGE || a->cmdline_size >= COMMAND_LINE_SIZE)
		return -EINVAL;
	if (a->mem_start & (PAGE_SIZE - 1) || a->mem_size < ZIMAGE_OFFSET + a->image_size)
		return -EINVAL;
	cmdline = kmalloc(a->cmdline_size + 1, GFP_KERNEL);
	atags = (void *)get_zeroed_page(GFP_KERNEL);
	error = -ENOMEM;
	if (!cmdline || !atags)
		goto out;
	error = -EFAULT;
	if (copy_from_user(cmdline, (const void __user *)a->cmdline, a->cmdline_size))
		goto out;
	atags_size = make_atags(atags, cmdline, a->cmdline_size, a->mem_start, a->mem_size);

	let_go();
	mem_start = a->mem_start;
	avoid_from = mem_start;
	avoid_to = mem_start + ZIMAGE_OFFSET + PAGE_ALIGN(a->image_size);
	error = add_segment(&e, mem_start + ATAGS_OFFSET, atags, atags_size, false);
	if (!error)
		error = add_segment(&e, mem_start + ZIMAGE_OFFSET, (const void *)a->image, a->image_size, true);
	if (!error)
		error = add(&e, IND_DONE);
	if (error) {
		let_go();
	} else {
		loaded = true;
		mark("loaded %u bytes and %zu of ATAGs in %u pages, the list at %08lx", a->image_size, atags_size, pages_held, first_indirection);
	}
out:
	list_for_each_entry_safe(page, next, &refused, lru) {
		list_del(&page->lru);
		__free_page(page);
	}
	free_page((unsigned long)atags);
	kfree(cmdline);
	return error;
}

#else

static long load_dt(const struct dwindle_kexec_load_dt *a)
{
	LIST_HEAD(refused);
	struct entries e = { .refused = &refused };
	struct page *page, *next;
	long error;

	if (!a->image_size || a->image_size > MOST_IMAGE || a->dtb_size < 40 || a->dtb_size > MOST_DTB)
		return -EINVAL;
	if (a->mem_start & (PAGE_SIZE - 1) || a->mem_size < DTB_OFFSET + MOST_DTB)
		return -EINVAL;
	let_go();
	mem_start = a->mem_start;
	avoid_from = mem_start;
	avoid_to = mem_start + ZIMAGE_OFFSET + PAGE_ALIGN(a->image_size);
	avoid_dtb_from = mem_start + DTB_OFFSET;
	avoid_dtb_to = avoid_dtb_from + PAGE_ALIGN(a->dtb_size);
	error = add_segment(&e, mem_start + DTB_OFFSET, (const void *)a->dtb, a->dtb_size, true);
	if (!error)
		error = add_segment(&e, mem_start + ZIMAGE_OFFSET, (const void *)a->image, a->image_size, true);
	if (!error)
		error = add(&e, IND_DONE);
	if (error) {
		let_go();
	} else {
		loaded = true;
		mark("loaded %u bytes and a %u-byte device tree in %u pages, the list at %08lx", a->image_size, a->dtb_size, pages_held, first_indirection);
	}
	list_for_each_entry_safe(page, next, &refused, lru) {
		list_del(&page->lru);
		__free_page(page);
	}
	return error;
}

/*
 * Every clock gate on, as the bootloader leaves them and as a kernel expects to find them.
 * This kernel has gated the clocks nothing used, and some drivers read their registers before
 * they ask for the clock: Lab126's fuse driver does, for the serial number, and on a clock
 * that's off the read never ends.
 */
#define CCM 0x020c4000
#define CCM_CCGR0 0x68
#define CCM_CCGRS 7

static void ungate_clocks(void)
{
	void __iomem *ccm = ioremap(CCM, 0x100);
	int i;

	if (!ccm)
		return;
	for (i = 0; i < CCM_CCGRS; i++)
		writel(0xffffffff, ccm + CCM_CCGR0 + 4 * i);
	iounmap(ccm);
}

/*
 * As 4.1's machine_kexec does it: devices down, the code that copies in a page of its own
 * with what it needs to know, and soft_restart, which turns the MMU, the caches and the L2
 * off and jumps to it. One CPU is online, as the kernel has only one.
 */
static void boot(void)
{
	LIST_HEAD(refused);
	struct page *control = a_page(&refused);
	struct page *page, *next;
	unsigned long control_at;

	list_for_each_entry_safe(page, next, &refused, lru) {
		list_del(&page->lru);
		__free_page(page);
	}
	if (!control || num_online_cpus() != 1)
		return;
	control_at = page_to_pfn(control) << PAGE_SHIFT;

	mark("1 shutting devices down");
	kernel_restart_prepare_fn(NULL);
	mark("2 devices are down");
	ungate_clocks();

	kexec_start_address = mem_start + ZIMAGE_OFFSET;
	kexec_indirection_page = first_indirection;
	/* A device tree's machine, which the decompressor doesn't look at. */
	kexec_mach_type = ~0UL;
	kexec_boot_atags = mem_start + DTB_OFFSET;
	memcpy(page_address(control), relocate_new_kernel, relocate_new_kernel_size);
	mark("3 to jump to %08lx with the code at %08lx, the list at %08lx and the tree at %08lx",
	     kexec_start_address, control_at, kexec_indirection_page, kexec_boot_atags);
	soft_restart_fn(control_at);
}

#endif

#ifndef DWINDLE_KEXEC_DT
static void boot(void)
{
	LIST_HEAD(refused);
	/* The code that copies has to be out of the way of the pages it copies too. */
	struct page *control = a_page(&refused);
	struct page *page, *next;
	unsigned long control_at;
	void *code;

	list_for_each_entry_safe(page, next, &refused, lru) {
		list_del(&page->lru);
		__free_page(page);
	}
	if (!control)
		return;
	control_at = page_to_pfn(control) << PAGE_SHIFT;
	code = page_address(control);

	mark("1 shutting devices down");
	kernel_restart_prepare_fn(NULL);
	mark("2 devices are down");

	kexec_start_address = mem_start + ZIMAGE_OFFSET;
	kexec_indirection_page = first_indirection;
	kexec_mach_type = __machine_arch_type;
	kexec_boot_atags = mem_start + ATAGS_OFFSET;
	memcpy(code, relocate_new_kernel, relocate_new_kernel_size);
	flush_icache_range((unsigned long)code, (unsigned long)code + PAGE_SIZE);
	mark("3 to jump to %08lx with the code at %08lx, the list at %08lx and ATAGs at %08lx, machine %lu",
	     kexec_start_address, control_at, kexec_indirection_page, kexec_boot_atags, kexec_mach_type);

	local_irq_disable();
	local_fiq_disable();
	setup_mm_for_reboot_fn(0);
	mark("4 mapped one to one");
	flush_cache_all();
	outer_flush_all();
	outer_disable();
	mark_l1("5 L2 off");
	cpu_proc_fin_fn();
	mark_l1("6 caches off, jumping");
	outer_inv_all();
	flush_cache_all();
	cpu_reset_fn(control_at);
}
#endif

static long kexec_ioctl(struct file *file, unsigned int command, unsigned long argument)
{
#ifndef DWINDLE_KEXEC_DT
	struct dwindle_kexec_load a;
#else
	struct dwindle_kexec_load_dt d;
#endif
	long result;

	if (!capable(CAP_SYS_BOOT))
		return -EPERM;
	mutex_lock(&lock);
	switch (command) {
#ifndef DWINDLE_KEXEC_DT
	case LOAD:
		result = copy_from_user(&a, (void __user *)argument, sizeof(a)) ? -EFAULT : load(&a);
		break;
#else
	case LOAD_DT:
		result = copy_from_user(&d, (void __user *)argument, sizeof(d)) ? -EFAULT : load_dt(&d);
		break;
#endif
	case EXEC:
		result = -ENOEXEC;
		if (loaded) {
			boot();
			result = -ENOMEM;
		}
		break;
	default:
		result = -ENOTTY;
	}
	mutex_unlock(&lock);
	return result;
}

static int kexec_open(struct inode *inode, struct file *file)
{
	return capable(CAP_SYS_BOOT) ? 0 : -EPERM;
}

static const struct file_operations kexec_operations = {
	.owner = THIS_MODULE,
	.open = kexec_open,
	.unlocked_ioctl = kexec_ioctl,
	.llseek = noop_llseek,
};

static struct miscdevice kexec_device = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "dwindle-kexec",
	.fops = &kexec_operations,
};

static int __init find(void *fn, const char *name)
{
	*(unsigned long *)fn = kallsyms_lookup_name(name);
	if (*(unsigned long *)fn)
		return 0;
	printk(KERN_ERR "dwindle_kexec: no %s in this kernel\n", name);
	return -ENOENT;
}

static int __init kexec_init(void)
{
#ifndef DWINDLE_KEXEC_DT
	int error = find(&setup_mm_for_reboot_fn, "setup_mm_for_reboot") ?:
		    find(&cpu_proc_fin_fn, "cpu_v7_proc_fin") ?:
		    find(&cpu_reset_fn, "cpu_v7_reset") ?:
		    find(&kernel_restart_prepare_fn, "kernel_restart_prepare");
#else
	int error = find(&soft_restart_fn, "soft_restart") ?:
		    find(&kernel_restart_prepare_fn, "kernel_restart_prepare");
#endif

	return error ?: misc_register(&kexec_device);
}

static void __exit kexec_exit(void)
{
	misc_deregister(&kexec_device);
	let_go();
}

module_init(kexec_init);
module_exit(kexec_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("kexec for a kernel built without it");
