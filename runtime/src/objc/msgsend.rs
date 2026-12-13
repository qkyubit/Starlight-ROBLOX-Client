//! objc_msgSend and friends. Fast path: probe the receiver class's cache (immutable
//! open-addressing table, see `Cache`) and tail-jump to the method. Miss: save every argument
//! register, ask `lookup` in Rust, restore, jump. Only r10/r11 are scratch: rax carries the
//! vector-register count of variadic calls and must reach the method intact.

use super::{Class, Id, Sel, isa, lookup};
use std::arch::naked_asm;

extern "C" fn msg_lookup(receiver: Id, sel: Sel) -> usize {
    lookup(receiver, isa(receiver), sel)
}

/// objc_super2: { receiver, current class }; the search starts at the current class's superclass.
extern "C" fn super_lookup(sup: *const [usize; 2], sel: Sel) -> usize {
    let [receiver, current] = unsafe { *sup };
    lookup(receiver, unsafe { (*(current as *mut Class)).superclass }, sel)
}

macro_rules! msgsend {
    ($name:ident, self = $self_:literal, sel = $sel:literal, nil_check = $nil:literal,
     class = [$($class:literal),*], hit_fixup = $fix:literal, args = [$($args:literal),*], lookup = $lookup:ident) => {
        #[unsafe(naked)]
        #[allow(non_snake_case)]
        pub extern "C" fn $name() {
            naked_asm!(
                $nil,
                $($class,)*
                "mov r11, [r10 + 16]",          // class->cache
                concat!("mov r10, ", $sel),
                "add r10, r10",                 // (sel >> 3) * 16 == (sel << 1) & mask
                "and r10, [r11]",
                "2:",
                concat!("cmp ", $sel, ", [r11 + r10 + 16]"),
                "je 3f",
                "cmp qword ptr [r11 + r10 + 16], 0",
                "je 4f",
                "add r10, 16",
                "and r10, [r11]",
                "jmp 2b",
                "3:",
                "mov r11, [r11 + r10 + 24]",
                $fix,
                "jmp r11",
                "4:",
                "push rbp",
                "mov rbp, rsp",
                "sub rsp, 192",
                "movdqa [rsp], xmm0", "movdqa [rsp + 16], xmm1", "movdqa [rsp + 32], xmm2", "movdqa [rsp + 48], xmm3",
                "movdqa [rsp + 64], xmm4", "movdqa [rsp + 80], xmm5", "movdqa [rsp + 96], xmm6", "movdqa [rsp + 112], xmm7",
                "mov [rsp + 128], rdi", "mov [rsp + 136], rsi", "mov [rsp + 144], rdx",
                "mov [rsp + 152], rcx", "mov [rsp + 160], r8", "mov [rsp + 168], r9", "mov [rsp + 176], rax",
                $($args,)*
                "call {lookup}",
                "mov r11, rax",
                "movdqa xmm0, [rsp]", "movdqa xmm1, [rsp + 16]", "movdqa xmm2, [rsp + 32]", "movdqa xmm3, [rsp + 48]",
                "movdqa xmm4, [rsp + 64]", "movdqa xmm5, [rsp + 80]", "movdqa xmm6, [rsp + 96]", "movdqa xmm7, [rsp + 112]",
                "mov rdi, [rsp + 128]", "mov rsi, [rsp + 136]", "mov rdx, [rsp + 144]",
                "mov rcx, [rsp + 152]", "mov r8, [rsp + 160]", "mov r9, [rsp + 168]", "mov rax, [rsp + 176]",
                "leave",
                $fix,
                "jmp r11",
                // nil receiver: every return register reads zero.
                "5:",
                "xor eax, eax",
                "xor edx, edx",
                "xorps xmm0, xmm0",
                "xorps xmm1, xmm1",
                "ret",
                lookup = sym $lookup,
            )
        }
    };
}

msgsend!(objc_msgSend, self = "rdi", sel = "rsi", nil_check = "test rdi, rdi\n jz 5f",
    class = ["mov r10, [rdi]"], hit_fixup = "", args = [], lookup = msg_lookup);

// Struct returns: rdi is the result buffer, so the receiver and selector move up one register.
msgsend!(objc_msgSend_stret, self = "rsi", sel = "rdx", nil_check = "test rsi, rsi\n jz 5f",
    class = ["mov r10, [rsi]"], hit_fixup = "", args = ["mov rdi, rsi", "mov rsi, rdx"], lookup = msg_lookup);

// rdi = objc_super2*: probe the superclass of super->class, then pass super->receiver as self.
msgsend!(objc_msgSendSuper2, self = "rdi", sel = "rsi", nil_check = "",
    class = ["mov r10, [rdi + 8]", "mov r10, [r10 + 8]"], hit_fixup = "mov rdi, [rdi]", args = [], lookup = super_lookup);

msgsend!(objc_msgSendSuper2_stret, self = "rsi", sel = "rdx", nil_check = "",
    class = ["mov r10, [rsi + 8]", "mov r10, [r10 + 8]"], hit_fixup = "mov rsi, [rsi]", args = ["mov rdi, rsi", "mov rsi, rdx"], lookup = super_lookup);
