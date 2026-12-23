// The allocator of the icount runs, linked into both binaries.
//
// What a request costs in glibc depends on what else lies in the heap: `realloc` looks at
// the neighbours of a block, and a large request first merges the small blocks that are
// free. So two binaries that make the very same requests can differ by some percent. Here
// a request always costs the same: it takes the first free block of its size class.
//
// For one thread. No memory goes back, and the process aborts when there is none left.

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#define ARENA ((size_t)256 << 20)
#define UNIT ((size_t)16)

// Lies in front of what is given out, and is one unit large.
struct head {
  uint32_t class; // the block has room for UNIT << class bytes
  uint32_t skipped; // of them lie in front of an aligned block
  uint64_t unused;
};

_Static_assert(sizeof(struct head) == UNIT, "a block begins at a unit");

static _Alignas(4096) unsigned char arena[ARENA];
static size_t used;
static void **lists[32];

static struct head *head_of(void *ptr) {
  return (struct head *)ptr - 1;
}

static size_t room_of(void *ptr) {
  return (UNIT << head_of(ptr)->class) - head_of(ptr)->skipped;
}

void *malloc(size_t size) {
  if (size > ARENA) {
    errno = ENOMEM;
    return NULL;
  }
  uint32_t class = size <= UNIT ? 0 : 60 - __builtin_clzll(size - 1);
  void **block = lists[class];
  if (block) {
    lists[class] = *block;
    return block;
  }
  size_t whole = sizeof(struct head) + (UNIT << class);
  if (whole > ARENA - used) {
    errno = ENOMEM;
    return NULL;
  }
  struct head *head = (struct head *)(arena + used);
  used += whole;
  *head = (struct head){class, 0, 0};
  return head + 1;
}

void free(void *ptr) {
  // The dynamic linker has made a few blocks of its own before this file was there.
  if ((uintptr_t)ptr - (uintptr_t)arena >= ARENA) {
    return;
  }
  struct head *head = head_of(ptr);
  void **block = (void **)((unsigned char *)ptr - head->skipped);
  *block = lists[head->class];
  lists[head->class] = block;
}

void *calloc(size_t count, size_t size) {
  size_t bytes;
  if (__builtin_mul_overflow(count, size, &bytes)) {
    errno = ENOMEM;
    return NULL;
  }
  void *ptr = malloc(bytes);
  return ptr ? memset(ptr, 0, bytes) : NULL;
}

void *realloc(void *ptr, size_t size) {
  if (!ptr) {
    return malloc(size);
  }
  size_t room = room_of(ptr);
  if (size <= room) {
    return ptr;
  }
  void *larger = malloc(size);
  if (larger) {
    memcpy(larger, ptr, room);
    free(ptr);
  }
  return larger;
}

void *memalign(size_t align, size_t size) {
  if (align <= UNIT) {
    return malloc(size);
  }
  unsigned char *ptr = size <= ARENA ? malloc(size + align) : NULL;
  size_t skipped = ptr ? -(uintptr_t)ptr & (align - 1) : 0;
  if (skipped) {
    struct head *head = head_of(ptr + skipped);
    *head = (struct head){head_of(ptr)->class, (uint32_t)skipped, 0};
  }
  return ptr ? ptr + skipped : NULL;
}

void *aligned_alloc(size_t align, size_t size) {
  return memalign(align, size);
}

int posix_memalign(void **out, size_t align, size_t size) {
  *out = memalign(align, size);
  return *out ? 0 : ENOMEM;
}

size_t malloc_usable_size(void *ptr) {
  return ptr ? room_of(ptr) : 0;
}
