SECTIONS {
  .text.hot : { *(.text.hot .text.hot.*) }
} INSERT BEFORE .text;

SECTIONS {
  .text.unlikely : { *(.text.unlikely .text.unlikely.*) }
} INSERT AFTER .text;
