ENTRY(_start)

USER_TEXT_BASE = 0x0000004000000000;

PHDRS
{
  text PT_LOAD FLAGS(5);
  data PT_LOAD FLAGS(6);
}

SECTIONS
{
  . = USER_TEXT_BASE;

  .text : ALIGN(0x1000)
  {
    KEEP(*(.text.start))
    *(.text .text.*)
  } :text

  .rodata : ALIGN(0x1000)
  {
    *(.rodata .rodata.*)
  } :text

  .genrt.test_marker : ALIGN(1)
  {
    KEEP(*(.genrt.test_marker))
  } :text

  . = ALIGN(0x1000);

  .data : ALIGN(0x1000)
  {
    *(.data .data.*)
  } :data

  .preinit_array : ALIGN(8) {
    __bothinit_array_start = .;
    KEEP(*(.preinit_array))
  } :data
  .init_array : ALIGN(8) {
    KEEP(*(SORT_BY_INIT_PRIORITY(.init_array.*)))
    KEEP(*(.init_array))
    __bothinit_array_end = .;
  } :data
  .fini_array : ALIGN(8) {
    __fini_array_start = .;
    KEEP(*(SORT_BY_INIT_PRIORITY(.fini_array.*)))
    KEEP(*(.fini_array))
    KEEP(*(.fini_array_onexit))
    __fini_array_end = .;
  } :data

  .bss (NOLOAD) : ALIGN(0x1000)
  {
    *(.bss .bss.*)
    *(COMMON)
  } :data

  __image_end = ALIGN(0x1000);

  /DISCARD/ :
  {
    *(.comment)
    *(.note .note.*)
    *(.eh_frame)
  }
}
