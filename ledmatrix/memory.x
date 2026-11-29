MEMORY {
    BOOT2 : ORIGIN = 0x10000000, LENGTH = 0x100
    /* Ends where the factory serial number starts, so an image can never overwrite it. */
    FLASH : ORIGIN = 0x10000100, LENGTH = 0xFF000 - 0x100
    SERIALNUM : ORIGIN = 0x100FF000, LENGTH = 4K
    RAM   : ORIGIN = 0x20000000, LENGTH = 256K
}

EXTERN(BOOT2_FIRMWARE)

SECTIONS {
    .boot2 ORIGIN(BOOT2) :
    {
        KEEP(*(.boot2));
    } > BOOT2
} INSERT BEFORE .text;
