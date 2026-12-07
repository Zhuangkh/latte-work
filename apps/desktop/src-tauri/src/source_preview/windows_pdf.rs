use std::time::Duration;
use windows::{
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Graphics::Imaging::BitmapEncoder,
    Storage::Streams::{
        Buffer, DataReader, DataWriter, InMemoryRandomAccessStream, InputStreamOptions,
    },
};

const UNAVAILABLE: &str = "无法生成 PDF 预览，请使用系统预览";
static RENDERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub(super) async fn preview(data: Vec<u8>) -> Result<Vec<u8>, String> {
    if !data.starts_with(b"%PDF-") {
        return Err("来源不是 PDF 文件".into());
    }
    let permit = RENDERS
        .try_acquire()
        .map_err(|_| "正在生成其他 PDF 预览，请稍后刷新")?;
    // Keep the permit on the worker if WinRT outlives the caller's deadline.
    let render = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        render(&data)
    });
    tokio::time::timeout(Duration::from_secs(10), render)
        .await
        .map_err(|_| "PDF 预览生成超时")?
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE.to_owned())
}

fn render(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    let source = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::new()?;
    writer.WriteBytes(data)?;
    anyhow::ensure!(source.WriteAsync(&writer.DetachBuffer()?)?.get()? as usize == data.len());
    source.Seek(0)?;
    let document = PdfDocument::LoadFromStreamAsync(&source)?.get()?;
    let page = document.GetPage(0)?;
    let size = page.Size()?;
    anyhow::ensure!(
        size.Width.is_finite() && size.Height.is_finite() && size.Width > 0. && size.Height > 0.
    );
    let scale = 1400. / size.Width.max(size.Height);
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth((size.Width * scale).round().clamp(1., 1400.) as u32)?;
    options.SetDestinationHeight((size.Height * scale).round().clamp(1., 1400.) as u32)?;
    options.SetBitmapEncoderId(BitmapEncoder::PngEncoderId()?)?;
    let output = InMemoryRandomAccessStream::new()?;
    page.RenderWithOptionsToStreamAsync(&output, &options)?
        .get()?;
    let size = output.Size()?;
    anyhow::ensure!((8..=8 * 1024 * 1024).contains(&size));
    output.Seek(0)?;
    let buffer = output
        .ReadAsync(
            &Buffer::Create(size as u32)?,
            size as u32,
            InputStreamOptions::None,
        )?
        .get()?;
    anyhow::ensure!(u64::from(buffer.Length()?) == size);
    let mut bytes = vec![0; size as usize];
    DataReader::FromBuffer(&buffer)?.ReadBytes(&mut bytes)?;
    anyhow::ensure!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn native_pdf_preview_renders_page_zero_and_rejects_invalid_input() {
        use std::fmt::Write;
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = vec![];
        for object in [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Resources << >> >>",
        ] {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj\n{object}\nendobj", offsets.len()).unwrap();
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 4\n0000000000 65535 f \n");
        for offset in offsets {
            writeln!(pdf, "{offset:010} 00000 n ").unwrap();
        }
        writeln!(
            pdf,
            "trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
        )
        .unwrap();
        let png = preview(pdf.into_bytes()).await.unwrap();
        let image = image::load_from_memory(&png).unwrap();
        assert_eq!((image.width(), image.height()), (700, 1400));
        assert_eq!(
            preview(b"%PDF-broken".to_vec()).await.unwrap_err(),
            UNAVAILABLE
        );
        assert_eq!(
            preview(b"plain text".to_vec()).await.unwrap_err(),
            "来源不是 PDF 文件"
        );
    }
}
