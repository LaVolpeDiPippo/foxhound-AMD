//! Graphics programs of the console's pipeline descriptions (device slot 0x1c8), inferred.
//!
//! A description gives a stage's GFX10 code and its metadata (the compute metadata's records
//! after a 0x10-byte header, [`crate::native::metadata_resources`]), but not the stage data an
//! `FSSM` record carries: the register image is undecoded. So what that data says is inferred
//! from the code, and a container is made that holds the code, the metadata, and the two
//! signatures the translator reads from a container (`ISG1`, `OSG1`), made from the same
//! inference. Every inference here is a guess (docs/native-host.md, "Guessed graphics
//! pipelines"), used only when asked for (`BAREMETAL_GUESS_GRAPHICS=1`):
//!
//! * a vertex shader fetches its own vertices (its VGPR inputs are the ids), so it has no
//!   attributes; its outputs are the `exp param<n>` it makes, each a `TEXCOORD<n>` of register n,
//!   with the channels it enables, and `SV_Position` after them;
//! * a pixel shader's attribute n is a `TEXCOORD<n>` of register n (so the interpolant of
//!   vertex parameter n), with the channels it reads; the VGPRs it reads on entry are, in order,
//!   barycentric pairs (when it interpolates), then position, front face, ancillary, coverage,
//!   with matching system-value elements declared in `ISG1`; its colour exports `exp mrt<n>` are
//!   targets of register n, in float (a compressed export is two FP16 values per dword);
//! * the wave size is inferred from wave64/wave32-only scalar mask instructions and high-half
//!   mask registers (`exec_hi`/`vcc_hi`), defaulting to 64 when neither signal is present.

use super::container::{SigElement, signature};
use crate::ShaderError::{self, Malformed};
use crate::dxbc::{FourCC, u32_at};
use crate::gfx10::{Fields, Instruction, Operand};
use crate::ir::{Inst, Program, Reg, Value};
use crate::native::{
    HwStage, NativeProgram, PsInput, RootParam, RootType, StageIo, Usage, VsOutput,
    expand_constants, metadata_resources,
};

/// The part a graphics piece pair is carried in: `"FSPG"`, u32 stage (0 vertex, 1 pixel), u32
/// code size, u32 metadata size, then the code and the metadata. Words may follow
/// ([`container_with_inputs`]), and then the pipeline's root signature ([`container_with_root`]).
pub const MAGIC: &[u8] = b"FSPG";

/// The tag that ends an `FSPG` part carrying the pipeline's root signature: the input words
/// (both, 0 for none), the blob, its size in bytes, then this tag. Ours, not the console's. A
/// reader that does not know it reads the input words and stops there, as before.
const ROOT_TAG: &[u8; 4] = b"RTS0";

/// The root slot a vertex shader's vertex buffer table (s0/s1) is given: no title root parameter.
pub const VERTEX_TABLE: u8 = 253;

/// Guessed pipelines' cross-stage convention for 16-bit parameters (docs/native-host.md, "16-bit
/// parameters of guessed pipelines"). Neither guessed stage knows which parameter dwords the
/// other packs as two f16 halves, so a vertex or mesh program exports every parameter channel
/// three times: as itself (`TEXCOORD<n>`), and its low and high halves each widened to f32
/// (`HALF<2n>`, `HALF<2n + 1>`), all interpolated. A pixel program's f16 interpolation of
/// attribute n reads the half it names from the `HALF` element; its 32-bit reads stay
/// `TEXCOORD<n>`. Interpolating each half as an f32 is what the console's f16 interpolation of
/// that half computes, up to the f16 rounding the pixel side applies.
pub(crate) const HALF: &str = "HALF";

/// Signature elements (of up to four channels) a guessed vertex or mesh program may export, the
/// halves included: Metal takes at most 124 scalar inputs to a fragment function (31 rows).
const MAX_ROWS: u32 = 31;

/// Where the metadata's records start (the header is 0x10 bytes).
const RECORDS: usize = 0x10;

/// A container with the part of `stage`'s `code` and `meta`, and the signatures inferred from the
/// code.
pub fn container(stage: HwStage, code: &[u8], meta: &[u8]) -> Result<Vec<u8>, ShaderError> {
    container_with_inputs(stage, code, meta, None, None)
}

/// [`container`], with a pixel program's input enables (`SPI_PS_INPUT_ENA`, [`ps_input_ena`])
/// and user SGPR count ([`ps_user_sgprs`]) when the description's register image gives them:
/// they say which input VGPRs the program gets, instead of the guess from the VGPRs it reads,
/// and how far its last root constants reach. The part carries them after the metadata: the
/// enables (0 for none), then the count when there is one.
pub fn container_with_inputs(
    stage: HwStage,
    code: &[u8],
    meta: &[u8],
    ps_input: Option<u32>,
    user_sgprs: Option<u8>,
) -> Result<Vec<u8>, ShaderError> {
    container_with_root(stage, code, meta, ps_input, user_sgprs, None)
}

/// [`container_with_inputs`], with the blob of the root signature the title created the pipeline
/// with (`RTS0`, bare or in a DXBC container), when it has one: its flags and parameters place
/// the heaps the program may index (`native::graphics_heaps`, #11). The part carries it after the
/// input words (both written, 0 for none), followed by its size and [`ROOT_TAG`].
pub fn container_with_root(
    stage: HwStage,
    code: &[u8],
    meta: &[u8],
    ps_input: Option<u32>,
    user_sgprs: Option<u8>,
    root: Option<&[u8]>,
) -> Result<Vec<u8>, ShaderError> {
    let ps_input = ps_input.filter(|_| stage == HwStage::Ps);
    let user_sgprs = user_sgprs.filter(|_| stage == HwStage::Ps);
    let (program, sigs) = infer_with(stage, code, meta, ps_input, user_sgprs, root)?;
    let mut part = MAGIC.to_vec();
    for w in [u32::from(program.stage == HwStage::Ps), code.len() as u32, meta.len() as u32] {
        part.extend(w.to_le_bytes());
    }
    part.extend(code);
    part.extend(meta);
    if ps_input.is_some() || user_sgprs.is_some() || root.is_some() {
        part.extend(ps_input.unwrap_or(0).to_le_bytes());
    }
    if user_sgprs.is_some() || root.is_some() {
        part.extend(u32::from(user_sgprs.unwrap_or(0)).to_le_bytes());
    }
    if let Some(root) = root {
        let size = u32::try_from(root.len()).map_err(|_| Malformed("FSPG root signature too large"))?;
        part.extend(root);
        part.extend(size.to_le_bytes());
        part.extend(ROOT_TAG);
    }
    let input = signature(&sigs.0, true);
    let output = signature(&sigs.1, false);
    let accc = FourCC::ACCC.0;
    let isg1 = FourCC::ISG1.0;
    let osg1 = FourCC::OSG1.0;
    Ok(super::container::build(&[
        (&accc, part.as_slice()),
        (&isg1, input.as_slice()),
        (&osg1, output.as_slice()),
    ]))
}

/// Wraps a serialized root signature as an RTS0 part in a DXBC container.
pub fn root_signature_container(part: &[u8]) -> Vec<u8> {
    let rts0 = FourCC::RTS0.0;
    super::container::build(&[(&rts0, part)])
}

/// Wraps an arbitrary native compiler payload as the `ACCC` part of a
/// DXBC container. Used by the compute and graphics deserializers to pass
/// FSPX through the same parser and shader cache as ordinary native programs.
pub fn accc_container(part: &[u8]) -> Vec<u8> {
    let accc = FourCC::ACCC.0;
    super::container::build(&[(&accc, part)])
}

/// The program of an `FSPG` part.
pub fn program(part: &[u8]) -> Result<NativeProgram, ShaderError> {
    let (stage, code_len, meta_len) =
        (u32_at(part, 4)?, u32_at(part, 8)? as usize, u32_at(part, 12)? as usize);
    let code = part.get(16..16 + code_len).ok_or(Malformed("FSPG code out of bounds"))?;
    let meta = part
        .get(16 + code_len..16 + code_len + meta_len)
        .ok_or(Malformed("FSPG metadata out of bounds"))?;
    let stage = if stage == 0 { HwStage::Vs } else { HwStage::Ps };
    // The input enables and the user SGPR count, when the part carries them (words after the
    // metadata).
    let ps_input = u32_at(part, 16 + code_len + meta_len).ok().filter(|&w| stage == HwStage::Ps && w != 0);
    let user_sgprs = u32_at(part, 20 + code_len + meta_len)
        .ok()
        .filter(|&n| stage == HwStage::Ps && (1..=32).contains(&n))
        .map(|n| n as u8);
    let root = root_of(part, 24 + code_len + meta_len);
    Ok(infer_with(stage, code, meta, ps_input, user_sgprs, root)?.0)
}

/// The root signature blob an `FSPG` part ends with ([`container_with_root`]): the part ends with
/// [`ROOT_TAG`] after the blob's size, and the blob starts at `at`, right after the input words.
fn root_of(part: &[u8], at: usize) -> Option<&[u8]> {
    let end = part.len().checked_sub(8)?;
    if &part[end + 4..] != ROOT_TAG {
        return None;
    }
    let size = u32_at(part, end).ok()? as usize;
    (end.checked_sub(size)? == at).then(|| &part[at..end])
}

/// A pixel program's input enables in a 0x1c8 description slot's register image (pair 0):
/// `SPI_PS_INPUT_ENA`, by the image's kind (word 1, as the host's blend registers are found). `None`
/// for an image of another kind, or one with no pixel inputs (0: no pixel stage).
/// Guess (docs/native-host.md, "Pixel input enables"): found by its values across 23,022
/// images (a word of 16 bits a pixel program's input VGPRs agree with, beside the word with the
/// interpolant count), not from a console document; the image holds one such word, taken as
/// both `SPI_PS_INPUT_ENA` and `SPI_PS_INPUT_ADDR` (which lays the VGPRs out).
pub fn ps_input_ena(image: &[u8]) -> Option<u32> {
    let at = match u32_at(image, 4).ok()? {
        4 => 0x58,
        6 => 0xac,
        _ => return None,
    };
    u32_at(image, at).ok().filter(|&w| w != 0 && w >> 16 == 0)
}

/// A pixel program's user SGPR count in a 0x1c8 description slot's register image (pair 0): the
/// `USER_SGPR` field (bits 1-5) of `SPI_SHADER_PGM_RSRC2_PS`, the word at 0x3c when the image's
/// word 1 is 4 and at 0x50 when it is 6. `None` for an image of another kind or a count of 0.
/// Guess (docs/native-host.md, "Pixel user SGPRs"): found by its values across 19,342 images, not
/// from a console document. In every image whose pixel program moves its primitive mask to M0 for
/// interpolation, the field is that mask's SGPR, the one after the user SGPRs, also in the 952
/// where it sits above the last root parameter the metadata names.
pub fn ps_user_sgprs(image: &[u8]) -> Option<u8> {
    let at = match u32_at(image, 4).ok()? {
        4 => 0x3c,
        6 => 0x50,
        _ => return None,
    };
    let n = (u32_at(image, at).ok()? >> 1 & 0x1F) as u8;
    (n != 0).then_some(n)
}

type Signatures = (Vec<SigElement>, Vec<SigElement>);

fn element(name: &str, index: u32, kind: u8, row: u32, mask: u8) -> SigElement {
    let lo = mask.trailing_zeros().min(3) as u8;
    let hi = 8 - mask.leading_zeros() as u8;
    SigElement {
        name: name.into(),
        index,
        kind,
        comp: 9,
        interp: 0,
        row: Some(row),
        col: lo,
        cols: hi.saturating_sub(lo).max(1),
        usage: 0,
        half: false,
    }
}

fn infer_with(
    stage: HwStage,
    code: &[u8],
    meta: &[u8],
    ps_input: Option<u32>,
    user_sgprs: Option<u8>,
    root: Option<&[u8]>,
) -> Result<(NativeProgram, Signatures), ShaderError> {
    if !matches!(stage, HwStage::Vs | HwStage::Ps) {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "a graphics stage but vertex and pixel",
        });
    }
    let list = crate::gfx10::decode(code)?;
    let wave64 = infer_wave64(&list);
    // A vertex stage that exports primitives is an NGG program, run as a mesh shader.
    let stage = if stage == HwStage::Vs
        && list.iter().any(|i| matches!(i.fields(wave64), Fields::Exp { target: EXP_PRIM, .. }))
    {
        HwStage::Ms
    } else {
        stage
    };
    let root_counts = root
        .map(|blob| crate::native::root_constant_counts(blob).ok_or(Malformed("graphics root signature is not a readable RTS0 blob")))
        .transpose()?;
    let (mut layout, used) = metadata_resources(meta, RECORDS, |slot| match root_counts.as_ref() {
        None => Ok(1),
        Some(counts) => counts
            .get(usize::from(slot))
            .copied()
            .flatten()
            .ok_or("root constants are not sized by the serialized graphics root signature"),
    })?;
    // The registers the program names: its VGPR count, and what it reads on entry.
    let p = crate::ir::build(code, wave64, 256)?;
    if root_counts.is_none() {
        expand_constants(&mut layout);
    }
    // Without a serialized root signature, the last vertex constants record
    // names only its first SGPR. Extend it through consecutive SGPRs that the
    // native program actually reads. The exact RTS0 count, when available,
    // remains authoritative.
    let vertex_constant_tail = (root_counts.is_none()
        && stage == HwStage::Vs
        && std::env::var_os("VICTORY_GUESS_VERTEX_CONSTANT_TAIL").is_none_or(|v| v != "0"))
        .then(|| layout.iter().max_by_key(|param| param.user_data))
        .flatten()
        .filter(|param| param.root == RootType::Constants)
        .map(|param| (param.slot, param.user_data));
    let occupied = |layout: &[RootParam], reg: u8| {
        let r = u32::from(reg);
        layout
            .iter()
            .any(|p| r >= u32::from(p.user_data) && r < u32::from(p.user_data) + p.sgprs)
    };
    // shortcut: SM 6.6 ResourceHeap / SamplerHeap SGPRs are inferred from 32-bit descriptor loads
    // (`hi == 0`) feeding resource/sampler instructions; upgrade when the register image or root
    // signature blob is decoded. The heaps the root signature's flags place
    // (`native::graphics_heaps`, a guess) may also be found through a waterfall's carry; without a
    // root signature, none.
    let flagged: Vec<(u8, RootType)> = root
        .map(|r| crate::native::graphics_heaps(r, &layout, user_sgprs))
        .unwrap_or_default()
        .into_iter()
        .map(|(user_data, kind)| (stage.user_sgpr(user_data), kind))
        .collect();
    // Root-signature flags place directly-indexed heaps after the
    // explicit parameters. The D3D12 register image does not disclose an
    // independent vertex-stage count, so the helper uses bounded inference.
    for (user_data, root) in flagged {
        if !occupied(&layout, user_data) {
            layout.push(RootParam {
                root,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data,
                slot: if root == RootType::SamplerHeap { 254 } else { 252 },
            });
        }
    }
    // Guess: the heaps' SGPRs follow the last root parameter's, so root constants the metadata
    // leaves at one SGPR, with no parameter after them but a heap, reach up to the heap (the
    // title's mesh programs read b500 as two dwords, the heap SGPR after them).
    for i in 0..layout.len() {
        let (start, end) = (layout[i].user_data, u32::from(layout[i].user_data) + layout[i].sgprs);
        let next = layout.iter().map(|p| p.user_data).filter(|&u| u > start).min();
        let heap = |u: u8| {
            layout.iter().any(|p| {
                p.user_data == u && matches!(p.root, RootType::ResourceHeap | RootType::SamplerHeap)
            })
        };
        if layout[i].root == RootType::Constants
            && let Some(next) = next.filter(|&u| u32::from(u) > end && heap(u))
        {
            layout[i].sgprs = u32::from(next - start);
        }
    }
    // Root constants that are a pixel program's last user data take the SGPRs after them (the
    // metadata names only their first), as compute's reach its user SGPR count
    // (`constants_to_the_end`): up to the user SGPR count of the register image when the
    // description gives one ([`ps_user_sgprs`]). Guess without it: up to the primitive mask,
    // which follows the user SGPRs and only reaches M0, when the program reads one (observed:
    // b500 in s10 to s14, the mask in s15, s13 read on entry); else as far as it reads them on
    // entry (the upscale program's b500 in s9 to s12, with no interpolation). A program that
    // leaves one of them unread stops that guess short: the Series X upscale program reads s9,
    // s10 and s12 of b500, and its image gives 13 user SGPRs.
    if stage == HwStage::Ps
        && let Some(last) = layout.iter_mut().max_by_key(|r| r.user_data)
        && last.root == RootType::Constants
    {
        let start = u32::from(last.user_data) + last.sgprs;
        let end = match user_sgprs {
            Some(n) => u32::from(n).max(start),
            None => {
                let live = |s: u32| {
                    p.inputs
                        .iter()
                        .find(|i| i.0 == Reg::S(s as u8))
                        .map(|i| i.1)
                };
                (start..32).find(|&s| live(s).is_none()).unwrap_or(32)
            }
        };
        last.sgprs = end - u32::from(last.user_data);
    }
    // A vertex shader's own vertex fetch: usually s0/s1 address the table of vertex buffer
    // descriptors it loads from (observed: `s_load_dwordx4 sN, s[0:1]` before its `buffer_load`),
    // unless metadata already occupies s0..s1 or an inferred vertex table sits at another pair.
    if stage == HwStage::Vs {
        let vt = (!occupied(&layout, 0) && !occupied(&layout, 1)).then_some(0);
        if let Some(user_data) = vt {
            layout.push(RootParam {
                root: RootType::Descriptor,
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data,
                slot: VERTEX_TABLE,
            });
        }
    }
    if let Some((slot, start)) = vertex_constant_tail {
        // The metadata gives only the first register of the last constant block. Continue
        // through consecutive scalar inputs, stopping at a gap or another inferred parameter.
        // Otherwise the vertex-table fallback reads those constants as zero.
        let limit = layout.iter().map(|param| param.user_data)
            .filter(|&reg| reg > start).min().unwrap_or(32).min(32);
        if let Some(param) = layout.iter_mut().find(|param| {
            param.slot == slot && param.user_data == start && param.root == RootType::Constants
        }) {
            let end = u32::from(start) + param.sgprs;
            param.sgprs += (end..u32::from(limit))
                .take_while(|&reg| p.inputs.iter().any(|&(input, _)| input == Reg::S(reg as u8)))
                .count() as u32;
        }
    }
    let top = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .flat_map(|i| i.reads.iter().chain(&i.writes))
        .filter_map(|r| match r.0 {
            Reg::V(n) => Some(u16::from(n) + 1),
            _ => None,
        })
        .max()
        .unwrap_or(1);
    let vgprs = top.next_multiple_of(4);
    // shortcut: live-in VGPR count is inferred from entry VGPRs explicitly read as instruction
    // sources (before any write), ignoring IR old-value ties of writes; upgrade when
    // `SPI_PS_INPUT_ADDR` is read from the register image.
    let live_in = explicit_entry_vgprs(&p)
        .into_iter()
        .map(|n| u16::from(n) + 1)
        .max()
        .unwrap_or(0);

    let (mut params, mut targets) = (Vec::<(u8, u8)>::new(), Vec::<(u8, u8)>::new());
    let mut attrs: Vec<(u8, u8, bool)> = Vec::new(); // (attribute, 32-bit channels, flat)
    let mut halves: Vec<(u8, u8, u8)> = Vec::new(); // (attribute, low, high halves' channels)
    let mut depth = false;
    let mut interpolates = false;
    for i in &list {
        let flat = i.name() == Some("v_interp_mov_f32");
        let f16 = i.name().is_some_and(|n| n.starts_with("v_interp") && n.ends_with("_f16"));
        let mut attr = |a: &Operand| {
            if let Operand::Attr { index, chan, high } = *a {
                let half = f16 || high;
                let bits = if half { 0 } else { 1 << chan };
                match attrs.iter_mut().find(|e| e.0 == index) {
                    Some(e) => {
                        e.1 |= bits;
                        e.2 &= flat;
                    }
                    None => attrs.push((index, bits, flat)),
                }
                if half {
                    let e = match halves.iter().position(|e| e.0 == index) {
                        Some(n) => &mut halves[n],
                        None => {
                            halves.push((index, 0, 0));
                            halves.last_mut().expect("pushed")
                        }
                    };
                    if high {
                        e.2 |= 1 << chan;
                    } else {
                        e.1 |= 1 << chan;
                    }
                }
                interpolates |= !flat;
            }
        };
        match i.fields(wave64) {
            Fields::Vintrp { attr: a, .. } => attr(&a),
            Fields::Valu(v) => v.src.iter().for_each(attr),
            Fields::Exp { target, src, .. } => {
                let mask = (0..4).filter(|&c| src[c].is_some()).fold(0u8, |m, c| m | 1 << c);
                match target {
                    0..=7 => targets.push((target, mask)),
                    8 => depth |= mask & 1 != 0,
                    32..=63 => params.push((target - 32, mask)),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let merge = |v: &mut Vec<(u8, u8)>| {
        let mut out: Vec<(u8, u8)> = Vec::new();
        for &(n, m) in v.iter() {
            match out.iter_mut().find(|e| e.0 == n) {
                Some(e) => e.1 |= m,
                None => out.push((n, m)),
            }
        }
        out.sort_unstable();
        *v = out;
    };
    merge(&mut params);
    merge(&mut targets);
    attrs.sort_unstable();

    let (io, sigs) = if stage != HwStage::Ps {
        let rows = params.iter().map(|p| u32::from(p.0) + 1).max().unwrap_or(0);
        let packing = packed_params(&p);
        let of = |n: u8| packing.get(&n).copied().unwrap_or(Packing::Plain);
        // Four channels whatever the code exports: Metal links a fragment input only to an
        // output of the same type, and the pixel side reads channels the code does not show.
        // A parameter only packing instructions make has its `TEXCOORD` last, if there is room.
        let mut outs: Vec<SigElement> = params
            .iter()
            .filter(|p| of(p.0) != Packing::Halves)
            .map(|&(n, _)| element("TEXCOORD", u32::from(n), 0, u32::from(n), 0xf))
            .collect();
        outs.push(element("SV_Position", 0, 3, rows, 0xf));
        let outputs = params
            .iter()
            .map(|&(n, _)| VsOutput {
                usage: Usage::Generic,
                row: n,
                param: n,
                fp16: false,
                pack2: false,
            })
            .collect();
        let io = if stage == HwStage::Ms {
            StageIo::Ms(mesh_io(&p, &list, wave64, outputs)?)
        } else {
            StageIo::Vs { inputs: Vec::new(), outputs }
        };
        // The halves (`HALF`) of each parameter that may hold them, as many as fit, by how
        // likely: a mesh stage's outputs take 16 bytes an element for each vertex, at most
        // 32 KiB in all (the converter's limit).
        let max = match &io {
            StageIo::Ms(ms) => (32 * 1024 / (16 * ms.max_vertices.max(1))).min(MAX_ROWS),
            _ => MAX_ROWS,
        } as usize;
        let mut next = rows + 1;
        let mut raw = Vec::new();
        for kind in [Packing::Halves, Packing::Mixed, Packing::Unknown] {
            for &(n, _) in params.iter().filter(|p| of(p.0) == kind) {
                if outs.len() + 2 <= max {
                    outs.push(element(HALF, 2 * u32::from(n), 0, next, 0xf));
                    outs.push(element(HALF, 2 * u32::from(n) + 1, 0, next + 1, 0xf));
                    next += 2;
                }
                if kind == Packing::Halves {
                    raw.push(n);
                }
            }
        }
        // The dwords of the parameters of halves too, as room allows (a pixel program may read
        // them as 32 bits, flat): after every parameter's halves.
        for n in raw {
            let halves = outs.iter().any(|o| o.name == HALF && o.index == 2 * u32::from(n));
            if !halves || outs.len() < max {
                outs.push(element("TEXCOORD", u32::from(n), 0, u32::from(n), 0xf));
            }
        }
        (io, (Vec::new(), outs))
    } else {
        let mut ins: Vec<SigElement> = attrs
            .iter()
            // Four channels, as the vertex side declares them; none for an attribute read only
            // as halves (whose vertex side may export no `TEXCOORD`).
            .filter(|a| a.1 != 0)
            .map(|&(n, _, _)| element("TEXCOORD", u32::from(n), 0, u32::from(n), 0xf))
            .collect();
        let mut next_row = attrs.iter().map(|a| u32::from(a.0) + 1).max().unwrap_or(0);
        halves.sort_unstable();
        for &(n, lo, hi) in &halves {
            for (index, m) in [(2 * u32::from(n), lo), (2 * u32::from(n) + 1, hi)] {
                if m != 0 {
                    // Four channels, as the vertex side declares them: Metal links an input
                    // only to an output of the same type.
                    ins.push(element(HALF, index, 0, next_row, 0xf));
                    next_row += 1;
                }
            }
        }
        let mut outs: Vec<SigElement> = targets
            .iter()
            .map(|&(n, m)| element("SV_Target", u32::from(n), 16, u32::from(n), m))
            .collect();
        if depth {
            outs.push(element("SV_Depth", 0, 17, 0, 1));
        }
        let inputs = attrs
            .iter()
            .map(|&(n, m, flat)| PsInput {
                usage: Usage::Generic,
                row: n,
                mask: m,
                attr: n,
                flat,
                fp16: false,
                pack2: false,
                row2: 0,
            })
            .collect();
        // Entry VGPRs, as `SPI_PS_INPUT_ADDR` enables them: barycentric pairs first (in common
        // order: PerspectiveCenter, PerspectiveCentroid, LinearCenter, LinearCentroid,
        // PerspectiveSample, LinearSample), then system values from position x (bit 8) on.
        // shortcut: without the register image, exact barycentric modes and sparse system-value
        // bits (e.g. FrontFace without Position.zw) cannot be distinguished; upgrade when
        // `SPI_PS_INPUT_ADDR` is decoded from the 0x1c8 register image.
        const BARY_BITS: [u32; 6] = [1, 2, 5, 6, 0, 4];
        let mut bary_pairs = barycentric_entry_vgprs(&p)
            .into_iter()
            .map(|r| usize::from(r) / 2 + 1)
            .max()
            .unwrap_or(0)
            .min(BARY_BITS.len());
        if interpolates && bary_pairs == 0 {
            bary_pairs = 1;
        }
        let mut addr = 0u32;
        let mut left = i32::from(live_in);
        for &bit in &BARY_BITS[..bary_pairs] {
            addr |= 1 << bit;
            left -= 2;
        }
        // Guess (docs/native-host.md, "Pixel input enables"): the last entry VGPR, when the code
        // reads it only as 16-bit words (SDWA `WORD_0` / `WORD_1` sources), is the fixed-point
        // position (bit 15: x in the low word, y in the high one), not a float system value;
        // the VGPRs before it are laid out as before.
        if left > 0 && live_in > 0 && word_only_entry_vgprs(&p).contains(&((live_in - 1) as u8)) {
            addr |= 1 << 15;
            left -= 1;
        }
        for bit in 8..=14 {
            if left > 0 {
                addr |= 1 << bit;
                left -= 1;
            }
        }
        // The register image's enables, when the description gives them, over the guess.
        if let Some(ena) = ps_input {
            addr = ena;
        }
        // The fixed-point position is made from the float one.
        if addr & (0xF << 8 | 1 << 15) != 0 {
            ins.push(SigElement {
                name: "SV_Position".into(),
                index: 0,
                kind: 3,
                comp: 9,
                interp: 4,
                row: Some(next_row),
                col: 0,
                cols: 4,
                usage: 0,
                half: false,
            });
            next_row += 1;
        }
        if addr & (1 << 12) != 0 {
            ins.push(SigElement {
                name: "SV_IsFrontFace".into(),
                index: 0,
                kind: 13,
                comp: 5,
                interp: 1,
                row: Some(next_row),
                col: 0,
                cols: 1,
                usage: 0,
                half: false,
            });
        }
        if addr & (1 << 13) != 0 {
            ins.push(SigElement {
                name: "SV_SampleIndex".into(),
                index: 0,
                kind: 12,
                comp: 5,
                interp: 0,
                row: None,
                col: 0,
                cols: 1,
                usage: 0,
                half: false,
            });
        }
        if addr & (1 << 14) != 0 {
            ins.push(SigElement {
                name: "SV_Coverage".into(),
                index: 0,
                kind: 14,
                comp: 5,
                interp: 0,
                row: None,
                col: 0,
                cols: 1,
                usage: 0,
                half: false,
            });
        }
        let db_shader_control = if uses_pops(&list) { 1 << 16 } else { 0 };
        (
            StageIo::Ps { inputs, input_addr: addr, db_shader_control, patches: Vec::new() },
            (ins, outs),
        )
    };
    normalize_root_user_data(stage, &mut layout)?;
    Ok((NativeProgram { stage, wave64, vgprs, layout, used, io, code: code.to_vec() }, sigs))
}

/// What a guessed parameter's dwords hold, from the instructions that make them (its channels'
/// values followed back through moves, `v_cndmask_b32` and joins to their sources).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Packing {
    /// 32-bit values: every source is a 32-bit operation (`*_f32` but a 16-bit conversion,
    /// `*_u32`, `*_i32`), an inline constant or a literal that is a normal f32 with a low half
    /// of 0.
    Plain,
    /// Two f16 halves a dword: every source is a packing or 16-bit instruction (`v_fma_mix*`,
    /// `v_cvt_pk*`, `v_cvt_f16_*`, `v_pack_b32_f16`, `v_pk_*`, `*_f16`), an inline constant or
    /// a literal that is no normal f32 (as halves such as 0x3c00 or 0xffffbc00 read).
    Halves,
    /// Some sources are of the second kind, others not.
    Mixed,
    /// Neither: loads, SGPRs, other literals and instructions, with no 16-bit source. Program
    /// inputs count as no source (ids, or what lanes that export nothing on a path hold).
    Unknown,
}

/// Each parameter's (`exp param<n>`) [`Packing`]. A guess (docs/native-host.md, "16-bit
/// parameters of guessed pipelines") that keeps the halves to the parameters that can need them.
fn packed_params(p: &Program) -> std::collections::HashMap<u8, Packing> {
    use std::collections::{HashMap, HashSet};
    const PLAIN: u8 = 1;
    const HALVES: u8 = 2;
    const OTHER: u8 = 4;
    let mut insts: HashMap<Value, &Inst> = HashMap::new();
    let mut phis: HashMap<Value, &[Value]> = HashMap::new();
    for b in &p.blocks {
        for ph in &b.phis {
            phis.insert(ph.value, &ph.args);
        }
        for i in &b.insts {
            for &(_, w) in &i.writes {
                insts.insert(w, i);
            }
        }
    }
    // The kinds of source a value comes from.
    let sources = |v: Value| {
        let (mut todo, mut seen, mut kinds) = (vec![v], HashSet::new(), 0u8);
        while let Some(v) = todo.pop() {
            if !seen.insert(v) {
                continue;
            }
            if let Some(args) = phis.get(&v) {
                todo.extend(args.iter().copied());
                continue;
            }
            let Some(i) = insts.get(&v) else { continue };
            let name = i.name();
            // A write to part of the dword (`sdwa.dst_sel`) that preserves the other bits leaves
            // what the parameter held there, and that old value is as much a source of this one.
            // A half packed into a dword is written one word at a time, and the last write before
            // an export is often a zero to the half the lane does not export (`v_cvt_f16_f32 v3,
            // v9`, then `v_mov_b32 v3, 0 dst_sel:WORD_1`), which would otherwise hide the half.
            if let Fields::Valu(f) = &i.fields
                && let Some(sd) = f.sdwa
                && sd.dst_sel < 6
                && sd.dst_unused == 2
                && let Some(Operand::Vector { reg, .. }) = f.dst
                && let Some(old) = i.read(Reg::V(reg))
            {
                todo.push(old);
            }
            let srcs = match (&i.fields, name) {
                (Fields::Valu(f), "v_mov_b32") => &f.src[..f.src.len().min(1)],
                (Fields::Valu(f), "v_cndmask_b32") => &f.src[..f.src.len().min(2)],
                (Fields::Valu(_), _)
                    if name.starts_with("v_cvt_pk")
                        || name.starts_with("v_cvt_f16_")
                        || name.starts_with("v_fma_mix")
                        || name.starts_with("v_pk_")
                        || name == "v_pack_b32_f16"
                        || name.ends_with("_f16") =>
                {
                    kinds |= HALVES;
                    continue;
                }
                (Fields::Valu(_), _)
                    if name.ends_with("_f32") || name.ends_with("_u32") || name.ends_with("_i32") =>
                {
                    kinds |= PLAIN;
                    continue;
                }
                _ => {
                    kinds |= OTHER;
                    continue;
                }
            };
            for s in srcs {
                match *s {
                    Operand::Const(_) => {}
                    Operand::Literal(0) => {}
                    Operand::Literal(x) if matches!(x >> 23 & 0xff, 0 | 0xff) => kinds |= HALVES,
                    Operand::Literal(x) if x & 0xffff == 0 => kinds |= PLAIN,
                    Operand::Literal(_) => kinds |= OTHER,
                    Operand::Vector { reg, .. } => match i.read(Reg::V(reg)) {
                        Some(v) => todo.push(v),
                        None => kinds |= OTHER,
                    },
                    _ => kinds |= OTHER,
                }
            }
        }
        kinds
    };
    let mut kinds: HashMap<u8, u8> = HashMap::new();
    for i in p.blocks.iter().flat_map(|b| &b.insts) {
        if let Fields::Exp { target: t @ 32..=63, src, .. } = &i.fields {
            let k = kinds.entry(t - 32).or_insert(0);
            for s in src.iter().flatten() {
                *k |= match *s {
                    Operand::Vector { reg, .. } => i.read(Reg::V(reg)).map_or(OTHER, sources),
                    _ => OTHER,
                };
            }
        }
    }
    kinds
        .into_iter()
        .map(|(n, k)| {
            let packing = match k {
                0 | PLAIN => Packing::Plain,
                HALVES => Packing::Halves,
                _ if k & HALVES != 0 => Packing::Mixed,
                _ => Packing::Unknown,
            };
            (n, packing)
        })
        .collect()
}

/// `exp prim`'s target.
const EXP_PRIM: u8 = 20;

/// What a mesh-style (NGG) vertex program's stage data would say, inferred from its code. All of
/// it is a guess (docs/native-host.md, "Mesh-style vertex programs"): the register image that
/// holds the group size is not decoded.
/// * The group id arrives in v5 times the group stride, and the program shifts it right
///   (`v_lshrrev_b32 vN, k, v5`): the group is `1 << k` lanes, which is also its maximum
///   vertex and primitive count (the title's programs count both in 7 bits plus one, k = 7).
/// * Triangles, every output per vertex, no clip distances.
/// * LDS: up to the highest `ds_*` offset plus 16 bytes.
// shortcut: LDS addresses are taken as constant 0 plus the offset (all the title's NGG programs
// share three dwords at offsets 0, 4 and 8); a computed address beyond would be out of bounds.
fn mesh_io(
    p: &Program,
    list: &[Instruction],
    wave64: bool,
    outputs: Vec<VsOutput>,
) -> Result<crate::native::MeshIo, ShaderError> {
    let group = p.inputs.iter().find(|i| i.0 == Reg::V(5)).map(|i| i.1);
    let shift = p.blocks.iter().flat_map(|b| &b.insts).find_map(|i| match &i.fields {
        Fields::Valu(v) if i.name() == "v_lshrrev_b32" && group.is_some_and(|g| i.reads.contains(&(Reg::V(5), g))) => {
            match v.src.first() {
                Some(&Operand::Const(c @ 128..=135)) => Some(u32::from(c - 128)),
                _ => None,
            }
        }
        _ => None,
    });
    let Some(shift) = shift else {
        return Err(ShaderError::Unsupported { offset: 0, what: "a mesh-style vertex program whose group stride is not a shift" });
    };
    let threads = 1 << shift;
    let lds_bytes = list
        .iter()
        .filter_map(|i| match i.fields(wave64) {
            Fields::Ds { offset0, offset1, gds: false, .. } => Some((u32::from(offset1) << 8 | u32::from(offset0)) + 16),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    Ok(crate::native::MeshIo {
        outputs,
        clip_cntl: 0,
        threads,
        max_vertices: threads,
        max_primitives: threads,
        topology: 2,
        lds_bytes,
    })
}

/// Infers whether `list` runs as wave64 (else wave32) from ISA signals rather than formatted text
/// (formatting with `wave64 = false` prints every implicit-VCC VALU op as `vcc_lo`).
/// Default is wave64 when neither wave64-only nor wave32-only signals are present.
fn infer_wave64(list: &[Instruction]) -> bool {
    let mut strong_w64 = false;
    let mut strong_w32 = false;
    let mut weak_w64 = false;
    let mut weak_w32 = false;
    for i in list {
        let name = i.name().unwrap_or("");
        let fields = i.fields(false);
        if name.ends_with("_saveexec_b64")
            || name.ends_with("_wrexec_b64")
            || matches!(name, "s_wqm_b64" | "s_quadmask_b64")
        {
            strong_w64 = true;
        }
        if name.ends_with("_saveexec_b32")
            || name.ends_with("_wrexec_b32")
            || matches!(name, "s_wqm_b32" | "s_quadmask_b32")
        {
            strong_w32 = true;
        }
        let (hi_exec, hi_vcc) = touches_hi_mask(&fields);
        if hi_exec {
            strong_w64 = true;
        }
        if hi_vcc {
            weak_w64 = true;
        }
        if let Fields::Sop { dst, src, .. } = &fields {
            let is_64 = name.ends_with("_b64") || name.ends_with("_u64") || name.ends_with("_i64");
            let is_32 = name.ends_with("_b32") || name.ends_with("_u32") || name.ends_with("_i32");
            for op in dst.iter().chain(src) {
                if let Operand::Scalar { code, .. } = *op {
                    if is_64 && code == 126 {
                        strong_w64 = true;
                    }
                    // A wave32 program may use the VCC pair as a spare 64-bit SGPR pair
                    // (`s_mov_b64 vcc, s[82:83]` beside `s_and_saveexec_b32`), so only weak.
                    if is_64 && code == 106 {
                        weak_w64 = true;
                    }
                    if is_32 && code == 126 {
                        weak_w32 = true;
                    }
                }
            }
        }
    }
    strong_w64 || (!strong_w32 && (weak_w64 || !weak_w32))
}

/// Whether `fields` (decoded with `wave64 = false`) explicitly names `exec_hi` (127) or `vcc_hi`
/// (107).
fn touches_hi_mask(fields: &Fields) -> (bool, bool) {
    let mut hi_exec = false;
    let mut hi_vcc = false;
    let mut check = |op: &Operand| {
        if let Operand::Scalar { code, .. } = *op {
            if code == 127 {
                hi_exec = true;
            } else if code == 107 {
                hi_vcc = true;
            }
        }
    };
    match fields {
        Fields::Sop { dst, src, .. } => dst.iter().chain(src).for_each(check),
        Fields::Smem { data, base, soffset, .. } => {
            data.iter().chain([base, soffset]).for_each(check);
        }
        Fields::Valu(v) => v.dst.iter().chain(&v.carry).chain(&v.src).for_each(check),
        Fields::Buffer { rsrc, soffset, .. } => {
            check(rsrc);
            check(soffset);
        }
        Fields::Image { rsrc, sampler, .. } => {
            check(rsrc);
            sampler.iter().for_each(check);
        }
        Fields::Flat { saddr, .. } => saddr.iter().for_each(check),
        Fields::Sopp { .. } | Fields::Vintrp { .. } | Fields::Ds { .. } | Fields::Exp { .. } => {}
    }
    (hi_exec, hi_vcc)
}

/// Whether a pixel shader uses Primitive Ordered Pixel Shading (POPS / ROVs).
fn uses_pops(list: &[Instruction]) -> bool {
    let is_pops_const = |op: &Operand| matches!(*op, Operand::Const(239));
    list.iter().any(|i| {
        let name = i.name().unwrap_or("");
        if name == "s_endpgm_ordered_ps_done" {
            return true;
        }
        match i.fields(false) {
            Fields::Sopp { imm } => {
                matches!(name, "s_sendmsg" | "s_sendmsghalt") && imm & 0xF == 7
            }
            Fields::Sop { src, .. } => src.iter().any(is_pops_const),
            Fields::Valu(v) => v.src.iter().any(is_pops_const),
            Fields::Smem { soffset, .. } | Fields::Buffer { soffset, .. } => {
                is_pops_const(&soffset)
            }
            _ => false,
        }
    })
}

/// Entry VGPRs that are explicitly read as source operands before being overwritten (ignoring
/// writes whose only read of the VGPR is the IR's inactive-lane old-value tie).
fn explicit_entry_vgprs(p: &Program) -> Vec<u8> {
    let entry: std::collections::HashMap<Value, u8> = p
        .inputs
        .iter()
        .filter_map(|&(reg, v)| match reg {
            Reg::V(n) => Some((v, n)),
            _ => None,
        })
        .collect();
    let mut found = Vec::new();
    let mark = |found: &mut Vec<u8>, inst: &Inst, reg: u8| {
        if let Some(v) = inst.read(Reg::V(reg))
            && let Some(&n) = entry.get(&v)
            && !found.contains(&n)
        {
            found.push(n);
        }
    };
    let mark_op = |found: &mut Vec<u8>, inst: &Inst, op: &Operand| {
        if let Operand::Vector { reg, dwords } = *op {
            for k in 0..dwords {
                if let Some(r) = reg.checked_add(k) {
                    mark(found, inst, r);
                }
            }
        }
    };
    for block in &p.blocks {
        for inst in &block.insts {
            let name = inst.name();
            match &inst.fields {
                Fields::Valu(v) => {
                    let src_indexed = matches!(
                        name,
                        "v_movrels_b32"
                            | "v_movrelsd_b32"
                            | "v_movrelsd_2_b32"
                            | "v_swaprel_b32"
                    );
                    for (idx, s) in v.src.iter().enumerate() {
                        if idx == 0
                            && src_indexed
                            && let Operand::Vector { reg, .. } = *s
                        {
                            for r in u16::from(reg)..p.vgprs {
                                mark(&mut found, inst, r as u8);
                            }
                        } else {
                            mark_op(&mut found, inst, s);
                        }
                    }
                    let reads_dst = name.contains("fmac")
                        || name.contains("_mac_")
                        || name.contains("dot2c")
                        || name.contains("dot4c")
                        || name.contains("dot8c")
                        || matches!(name, "v_swap_b32" | "v_swaprel_b32" | "v_writelane_b32");
                    if reads_dst && let Some(d) = &v.dst {
                        if name == "v_swaprel_b32"
                            && let Operand::Vector { reg, .. } = *d
                        {
                            for r in u16::from(reg)..p.vgprs {
                                mark(&mut found, inst, r as u8);
                            }
                        } else {
                            mark_op(&mut found, inst, d);
                        }
                    }
                }
                Fields::Vintrp { dst, src, .. } => {
                    mark_op(&mut found, inst, src);
                    if name == "v_interp_p2_f32" {
                        mark_op(&mut found, inst, dst);
                    }
                }
                Fields::Ds { addr, data, .. } => {
                    for o in addr.iter().chain(data) {
                        mark_op(&mut found, inst, o);
                    }
                }
                Fields::Buffer { data, addr, offen, idxen, .. } => {
                    if *offen || *idxen {
                        mark_op(&mut found, inst, addr);
                    }
                    if (name.contains("_store_") || name.contains("_atomic_"))
                        && let Some(d) = data
                    {
                        mark_op(&mut found, inst, d);
                    }
                }
                Fields::Image { data, addr, .. } => {
                    for a in addr {
                        mark_op(&mut found, inst, a);
                    }
                    if name.contains("_store") || name.contains("_atomic_") {
                        mark_op(&mut found, inst, data);
                    }
                }
                Fields::Flat { addr, data, .. } => {
                    for o in [addr, data].into_iter().flatten() {
                        mark_op(&mut found, inst, o);
                    }
                }
                Fields::Exp { src, .. } => {
                    for s in src.iter().flatten() {
                        mark_op(&mut found, inst, s);
                    }
                }
                Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } => {}
            }
        }
    }
    found
}

/// Entry VGPRs every explicit read of which is a VALU source taken as a 16-bit word (SDWA
/// `WORD_0` / `WORD_1`): how console code unpacks the fixed-point pixel position.
fn word_only_entry_vgprs(p: &Program) -> Vec<u8> {
    let entry: std::collections::HashMap<Value, u8> = p
        .inputs
        .iter()
        .filter_map(|&(reg, v)| match reg {
            Reg::V(n) => Some((v, n)),
            _ => None,
        })
        .collect();
    let (mut words, mut other) = (Vec::new(), Vec::new());
    for inst in p.blocks.iter().flat_map(|b| &b.insts) {
        let Fields::Valu(v) = &inst.fields else { continue };
        for (idx, s) in v.src.iter().enumerate() {
            let Operand::Vector { reg, dwords } = *s else { continue };
            for r in (0..dwords).filter_map(|k| reg.checked_add(k)) {
                let Some(&n) = inst.read(Reg::V(r)).and_then(|v| entry.get(&v)) else { continue };
                let word = dwords == 1
                    && v.sdwa.is_some_and(|w| w.src_sel.get(idx).is_some_and(|&sel| sel == 4 || sel == 5));
                let list = if word { &mut words } else { &mut other };
                if !list.contains(&n) {
                    list.push(n);
                }
            }
        }
    }
    // Reads the walk above does not classify (interpolation, memory addresses, exports...).
    let all = explicit_entry_vgprs(p);
    words.retain(|n| !other.contains(n) && all.contains(n));
    words
}

/// Entry VGPR indices read as barycentrics (`i`/`j`) by `v_interp_p1*` / `v_interp_p2*`,
/// following plain `v_mov_b32` copies and phis.
fn barycentric_entry_vgprs(p: &Program) -> Vec<u8> {
    let entry: std::collections::HashMap<Value, u8> = p
        .inputs
        .iter()
        .filter_map(|&(reg, v)| match reg {
            Reg::V(n) => Some((v, n)),
            _ => None,
        })
        .collect();
    let defs: std::collections::HashMap<Value, &Inst> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .flat_map(|i| i.writes.iter().map(move |w| (w.1, i)))
        .collect();
    let phis: std::collections::HashMap<Value, &[Value]> = p
        .blocks
        .iter()
        .flat_map(|b| &b.phis)
        .map(|phi| (phi.value, phi.args.as_slice()))
        .collect();

    let mut out = Vec::new();
    let mut trace = |start: Value| {
        let mut stack = vec![start];
        let mut seen = Vec::new();
        while let Some(v) = stack.pop() {
            if seen.contains(&v) {
                continue;
            }
            seen.push(v);
            if let Some(&n) = entry.get(&v) {
                if !out.contains(&n) {
                    out.push(n);
                }
            } else if let Some(&args) = phis.get(&v) {
                stack.extend_from_slice(args);
            } else if let Some(&inst) = defs.get(&v)
                && inst.name() == "v_mov_b32"
                && let Fields::Valu(f) = &inst.fields
                && f.abs == 0
                && f.neg == 0
                && f.sdwa.is_none()
                && f.dpp.is_none()
                && let Some(&Operand::Vector { reg, .. }) = f.src.first()
                && let Some(src_v) = inst.read(Reg::V(reg))
            {
                stack.push(src_v);
            }
        }
    };

    for block in &p.blocks {
        for inst in &block.insts {
            let name = inst.name();
            match &inst.fields {
                Fields::Vintrp { src: Operand::Vector { reg, .. }, .. }
                    if matches!(name, "v_interp_p1_f32" | "v_interp_p2_f32") =>
                {
                    if let Some(v) = inst.read(Reg::V(*reg)) {
                        trace(v);
                    }
                }
                Fields::Valu(v) if matches!(name, "v_interp_p1ll_f16" | "v_interp_p2_f16") => {
                    if let Some(&Operand::Vector { reg, .. }) = v.src.get(1)
                        && let Some(val) = inst.read(Reg::V(reg))
                    {
                        trace(val);
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// Converts the absolute SGPR numbers carried by FSPG mesh metadata to
/// the zero-based user-data indices consumed by the resource tracer.
/// Mesh/merged stages reserve s0..s7 for system values; the tracer adds
/// that prefix through HwStage::user_sgpr(), so it must be removed exactly
/// once when the FSPG layout is decoded.
fn normalize_root_user_data(stage: HwStage, layout: &mut [RootParam]) -> Result<(), ShaderError> {
    if stage != HwStage::Ms {
        return Ok(());
    }
    for param in layout {
        param.user_data = param
            .user_data
            .checked_sub(8)
            .ok_or(Malformed("mesh root parameter overlaps system SGPRs"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(user_data: u8, slot: u8) -> RootParam {
        RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data,
            slot,
        }
    }

    #[test]
    fn mesh_metadata_sgprs_become_user_data_indices_once() {
        let mut layout = [root(8, 0), root(9, 1), root(13, 5)];
        normalize_root_user_data(HwStage::Ms, &mut layout).unwrap();
        assert_eq!(
            layout.iter().map(|p| p.user_data).collect::<Vec<_>>(),
            [0, 1, 5]
        );

        // Other stages' metadata is already relative to their user-data base.
        let mut vertex = [root(8, 0)];
        normalize_root_user_data(HwStage::Vs, &mut vertex).unwrap();
        assert_eq!(vertex[0].user_data, 8);
    }

    #[test]
    fn mesh_metadata_cannot_claim_a_system_sgpr_as_root_data() {
        let mut layout = [root(7, 0)];
        assert!(matches!(
            normalize_root_user_data(HwStage::Ms, &mut layout),
            Err(ShaderError::Malformed("mesh root parameter overlaps system SGPRs"))
        ));
    }
}

