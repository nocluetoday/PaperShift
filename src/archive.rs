use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub struct Archive {
    zip: ZipArchive<File>,
    remaining: usize,
}
impl Archive {
    pub fn open(input: &Path) -> Result<Self, String> {
        let file = File::open(input).map_err(|e| e.to_string())?;
        let zip =
            ZipArchive::new(file).map_err(|_| "This file is damaged or password protected.")?;
        Ok(Self {
            zip,
            remaining: 256 * 1024 * 1024,
        })
    }
    pub fn names(&self) -> Vec<String> {
        self.zip.file_names().map(str::to_owned).collect()
    }
    pub fn bytes(&mut self, name: &str) -> Result<Vec<u8>, String> {
        let file = self
            .zip
            .by_name(name)
            .map_err(|_| format!("Missing part: {name}"))?;
        let cap = self.remaining.min(64 * 1024 * 1024);
        if file.size() > cap as u64 {
            return Err("Office document exceeds the import limit.".into());
        }
        let mut data = Vec::new();
        file.take(cap as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.len() > cap {
            return Err("Office document exceeds the import limit.".into());
        }
        self.remaining -= data.len();
        Ok(data)
    }
    pub fn text(&mut self, name: &str) -> Result<String, String> {
        String::from_utf8(self.bytes(name)?).map_err(|_| format!("Invalid XML encoding: {name}"))
    }
}

// Only called with our generated private DOCX staging directory.
pub fn package(root: &Path, output: &Path) -> Result<(), String> {
    fn append(dir: &Path, root: &Path, zip: &mut ZipWriter<File>) -> std::io::Result<()> {
        for item in std::fs::read_dir(dir)? {
            let path = item?.path();
            if path.is_dir() {
                append(&path, root, zip)?
            } else {
                let name = path.strip_prefix(root).unwrap().to_string_lossy();
                zip.start_file(
                    name,
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )?;
                zip.write_all(&std::fs::read(path)?)?;
            }
        }
        Ok(())
    }
    let mut zip = ZipWriter::new(File::create(output).map_err(|e| e.to_string())?);
    append(root, root, &mut zip).map_err(|e| e.to_string())?;
    zip.finish().map_err(|e| e.to_string())?;
    Ok(())
}
