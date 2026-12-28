//! The few eBPF instructions the programs use, and labels for their jumps.

// Opcodes (linux/bpf_common.h, linux/bpf.h). ALU is 32-bit (zero-extends),
// ALU64 64-bit; JMP32 compares the low 32 bits.
pub(super) const LDX_MEM_W: u8 = 0x61; // dst = *(u32 *)(src + off)
pub(super) const ALU64_MOV_X: u8 = 0xbf;
pub(super) const ALU64_MOV_K: u8 = 0xb7;
pub(super) const ALU64_ADD_K: u8 = 0x07;
pub(super) const ALU_MOV_X: u8 = 0xbc;
pub(super) const ALU_AND_K: u8 = 0x54;
pub(super) const ALU_RSH_K: u8 = 0x74;
pub(super) const JMP_JA: u8 = 0x05;
pub(super) const JMP_JEQ_K: u8 = 0x15;
pub(super) const JMP_JNE_K: u8 = 0x55;
pub(super) const JMP32_JNE_K: u8 = 0x56;
pub(super) const JMP_CALL: u8 = 0x85;
pub(super) const JMP_EXIT: u8 = 0x95;

pub(super) const FUNC_SKB_LOAD_BYTES: i32 = 26;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Insn {
    pub code: u8,
    pub dst: u8,
    pub src: u8,
    pub off: i16,
    pub imm: i32,
}

impl Insn {
    pub(super) fn encode(&self) -> [u8; 8] {
        // struct bpf_insn's dst_reg:4/src_reg:4 bitfield follows byte order.
        let regs = if cfg!(target_endian = "little") {
            self.dst | (self.src << 4)
        } else {
            (self.dst << 4) | self.src
        };
        let mut b = [0u8; 8];
        b[0] = self.code;
        b[1] = regs;
        b[2..4].copy_from_slice(&self.off.to_ne_bytes());
        b[4..8].copy_from_slice(&self.imm.to_ne_bytes());
        b
    }
}

/// Instructions with forward jumps to labels.
#[derive(Default)]
pub(super) struct Asm {
    insns: Vec<Insn>,
    labels: Vec<Option<usize>>,
    pub(super) fixups: Vec<(usize, usize)>,
}

impl Asm {
    pub(super) fn op(&mut self, code: u8, dst: u8, src: u8, off: i16, imm: i32) {
        self.insns.push(Insn {
            code,
            dst,
            src,
            off,
            imm,
        });
    }

    pub(super) fn label(&mut self) -> usize {
        self.labels.push(None);
        self.labels.len() - 1
    }

    pub(super) fn bind(&mut self, l: usize) {
        self.labels[l] = Some(self.insns.len());
    }

    pub(super) fn jump(&mut self, code: u8, dst: u8, imm: i32, l: usize) {
        self.fixups.push((self.insns.len(), l));
        self.op(code, dst, 0, 0, imm);
    }

    pub(super) fn ret(&mut self, v: i32) {
        self.op(ALU64_MOV_K, 0, 0, 0, v);
        self.op(JMP_EXIT, 0, 0, 0, 0);
    }

    /// An error if a jump is longer than an instruction can hold: cut short,
    /// it would go elsewhere.
    pub(super) fn finish(mut self) -> Result<Vec<Insn>, String> {
        for (at, l) in self.fixups {
            let target = self.labels[l].expect("unbound label");
            self.insns[at].off = i16::try_from(target as isize - at as isize - 1)
                .map_err(|_| "the list is too long for one program".to_string())?;
        }
        Ok(self.insns)
    }
}
