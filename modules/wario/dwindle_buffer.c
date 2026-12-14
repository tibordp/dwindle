// SPDX-License-Identifier: GPL-2.0
/*
 * Memory for an app and PID 1 to share, which an app can't take away.
 *
 * A file on a tmpfs can be truncated by anyone with a writable descriptor, which an app needs
 * to map it, and reading a truncated page is a SIGBUS for whoever's reading. Later
 * kernels have memfd seals for that, but this one doesn't. This buffer isn't a regular file, so
 * ftruncate() doesn't apply, and its pages are all there from the start.
 *
 * Only root can open one. It gets a size once, with SET_SIZE, before being handed over.
 * After that all there is to do with it is mmap() it, shared.
 */

#include <linux/capability.h>
#include <linux/fs.h>
#include <linux/gfp.h>
#include <linux/miscdevice.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/slab.h>
#include <linux/version.h>

#if LINUX_VERSION_CODE < KERNEL_VERSION(2, 6, 37)
/* As 2.6.37 added it, for the Kindle 4's 2.6.31: seeking changes nothing. */
static loff_t noop_llseek(struct file *file, loff_t offset, int origin)
{
	return file->f_pos;
}
#endif

#define SET_SIZE _IO('D', 0)
#define MOST_PAGES ((32UL << 20) >> PAGE_SHIFT)

struct buffer {
	struct mutex lock;
	unsigned long count;
	struct page **pages;
};

static void free_pages_of(struct page **pages, unsigned long count)
{
	while (count)
		__free_page(pages[--count]);
	kfree(pages);
}

static int buffer_open(struct inode *inode, struct file *file)
{
	struct buffer *buffer;

	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;
	buffer = kzalloc(sizeof(*buffer), GFP_KERNEL);
	if (!buffer)
		return -ENOMEM;
	mutex_init(&buffer->lock);
	file->private_data = buffer;
	return 0;
}

/* The last mapping holds the file open, so this is after they've all gone. */
static int buffer_release(struct inode *inode, struct file *file)
{
	struct buffer *buffer = file->private_data;

	if (buffer->count)
		free_pages_of(buffer->pages, buffer->count);
	kfree(buffer);
	return 0;
}

static long set_size(struct buffer *buffer, unsigned long bytes)
{
	unsigned long count = PAGE_ALIGN(bytes) >> PAGE_SHIFT;
	struct page **pages;
	unsigned long i;

	if (buffer->count)
		return -EBUSY;
	if (!count || count > MOST_PAGES)
		return -EINVAL;
	pages = kcalloc(count, sizeof(*pages), GFP_KERNEL);
	if (!pages)
		return -ENOMEM;
	/* One at a time, as a screenful in one piece is a lot to ask of a kernel that's been up a while. */
	for (i = 0; i < count; i++) {
		pages[i] = alloc_page(GFP_KERNEL | __GFP_ZERO);
		if (!pages[i]) {
			free_pages_of(pages, i);
			return -ENOMEM;
		}
	}
	buffer->pages = pages;
	buffer->count = count;
	return 0;
}

static long buffer_ioctl(struct file *file, unsigned int command, unsigned long argument)
{
	struct buffer *buffer = file->private_data;
	long result;

	if (command != SET_SIZE)
		return -ENOTTY;
	mutex_lock(&buffer->lock);
	result = set_size(buffer, argument);
	mutex_unlock(&buffer->lock);
	return result;
}

static int map_pages(struct buffer *buffer, struct vm_area_struct *vma)
{
	unsigned long count = (vma->vm_end - vma->vm_start) >> PAGE_SHIFT;
	unsigned long i;
	int error;

	if (!(vma->vm_flags & VM_SHARED))
		return -EINVAL;
	if (vma->vm_pgoff || count > buffer->count)
		return -EINVAL;
	/* All there from here on, so there's no fault to handle, and mremap() can't ask for more. */
	vma->vm_flags |= VM_DONTEXPAND;
	for (i = 0; i < count; i++) {
		error = vm_insert_page(vma, vma->vm_start + (i << PAGE_SHIFT), buffer->pages[i]);
		if (error)
			return error;
	}
	return 0;
}

static int buffer_mmap(struct file *file, struct vm_area_struct *vma)
{
	struct buffer *buffer = file->private_data;
	int result;

	mutex_lock(&buffer->lock);
	result = map_pages(buffer, vma);
	mutex_unlock(&buffer->lock);
	return result;
}

static const struct file_operations buffer_operations = {
	.owner = THIS_MODULE,
	.open = buffer_open,
	.release = buffer_release,
	.unlocked_ioctl = buffer_ioctl,
	.mmap = buffer_mmap,
	.llseek = noop_llseek,
};

static struct miscdevice buffer_device = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "dwindle-buffer",
	.fops = &buffer_operations,
};

static int __init buffer_init(void)
{
	return misc_register(&buffer_device);
}

static void __exit buffer_exit(void)
{
	misc_deregister(&buffer_device);
}

module_init(buffer_init);
module_exit(buffer_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("Memory shared with an app that the app can't truncate");
