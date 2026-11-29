//! Saving/loading designs (JSON) and STL import/export.

use crate::scene::Document;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

const FORMAT: &str = "tinkerrust-design";

#[derive(Serialize, Deserialize)]
struct FileFmt {
    format: String,
    version: u32,
    doc: Document,
}

pub fn save(path: &Path, doc: &Document) -> Result<(), String> {
    let f = FileFmt { format: FORMAT.into(), version: 1, doc: doc.clone() };
    let s = serde_json::to_string_pretty(&f).map_err(|e| e.to_string())?;
    std::fs::write(path, s).map_err(|e| e.to_string())
}

pub fn load(path: &Path) -> Result<Document, String> {
    let s = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let f: FileFmt = serde_json::from_str(&s).map_err(|e| format!("not a valid design file: {e}"))?;
    if f.format != FORMAT {
        return Err("not a TinkerRust design file".into());
    }
    let mut doc = f.doc;
    doc.normalize_ids();
    doc.ensure_meshes();
    Ok(doc)
}

pub fn export_stl(path: &Path, tris: &[[Vec3; 3]]) -> Result<(), String> {
    let mut buf: Vec<u8> = Vec::with_capacity(84 + tris.len() * 50);
    let mut header = [0u8; 80];
    let h = b"TinkerRust 3D binary STL (units: mm)";
    header[..h.len()].copy_from_slice(h);
    buf.extend_from_slice(&header);
    buf.extend_from_slice(&(tris.len() as u32).to_le_bytes());
    for t in tris {
        let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
        for v in [n, t[0], t[1], t[2]] {
            for c in v.to_array() {
                buf.extend_from_slice(&c.to_le_bytes());
            }
        }
        buf.extend_from_slice(&0u16.to_le_bytes());
    }
    let mut f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    f.write_all(&buf).map_err(|e| e.to_string())
}

pub fn import_stl(path: &Path) -> Result<Vec<[Vec3; 3]>, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    parse_stl(&data)
}

pub fn parse_stl(data: &[u8]) -> Result<Vec<[Vec3; 3]>, String> {
    let binary = data.len() >= 84 && {
        let n = u32::from_le_bytes(data[80..84].try_into().unwrap()) as usize;
        84 + n * 50 == data.len()
    };
    let mut out = Vec::new();
    if binary {
        let n = u32::from_le_bytes(data[80..84].try_into().unwrap()) as usize;
        let f = |o: usize| f32::from_le_bytes(data[o..o + 4].try_into().unwrap());
        for i in 0..n {
            let b = 84 + i * 50 + 12;
            let v = |k: usize| Vec3::new(f(b + k * 12), f(b + k * 12 + 4), f(b + k * 12 + 8));
            out.push([v(0), v(1), v(2)]);
        }
    } else {
        let text = String::from_utf8_lossy(data);
        let mut verts = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.trim().strip_prefix("vertex") {
                let c: Vec<f32> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if c.len() == 3 {
                    verts.push(Vec3::new(c[0], c[1], c[2]));
                }
            }
        }
        for c in verts.chunks_exact(3) {
            out.push([c[0], c[1], c[2]]);
        }
    }
    if out.is_empty() {
        return Err("no triangles found in STL file".into());
    }
    if out.iter().flatten().any(|v| !v.is_finite()) {
        return Err("STL contains invalid coordinates".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stl_roundtrip() {
        let tris = vec![[Vec3::ZERO, Vec3::X, Vec3::Y], [Vec3::Z, Vec3::X, Vec3::Y]];
        let dir = std::env::temp_dir().join("tinkerrust_test.stl");
        export_stl(&dir, &tris).unwrap();
        let back = import_stl(&dir).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[1][0], Vec3::Z);
        let _ = std::fs::remove_file(dir);
    }

    #[test]
    fn ascii_stl() {
        let s = "solid x\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid x\n";
        assert_eq!(parse_stl(s.as_bytes()).unwrap().len(), 1);
    }
}
