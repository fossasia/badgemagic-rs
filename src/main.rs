#![warn(clippy::all, clippy::pedantic)]
#![allow(clippy::unnecessary_debug_formatting)]
#![allow(clippy::too_many_lines)]

use std::{fs, io::BufReader, path::PathBuf};

use anyhow::{Context, Result};
use badgemagic::{
    ble::Device as BleDevice,
    protocol::{Brightness, Mode, PayloadBuffer, Speed, Style},
    usb_hid::Device as UsbDevice,
};
use base64::Engine;
use clap::{Parser, ValueEnum};
use embedded_graphics::{
    geometry::Point,
    image::{Image, ImageRawLE},
    pixelcolor::BinaryColor,
    text::Text,
    Drawable, Pixel,
};
use image::{
    codecs::gif::GifDecoder, imageops::FilterType, AnimationDecoder, ImageReader,
    Pixel as ImagePixel,
};
use serde::Deserialize;
use u8g2_fonts::{fonts::u8g2_font_lucasfont_alternate_tf, U8g2TextStyle};

#[derive(Parser)]
/// Upload a configuration with up to 8 messages to an LED badge
#[clap(
    version = badgemagic::cli::VERSION,
    author,
    help_template = "\
{before-help}{name} {version}
{author-with-newline}
{about-with-newline}
{usage-heading} {usage}

{all-args}{after-help}
    ",
)]
struct Args {
    /// File format of the config file (toml, json)
    #[clap(long)]
    format: Option<String>,

    /// Transport protocol to use
    #[clap(long)]
    transport: TransportProtocol,

    /// Device name for BLE device discovery
    #[clap(long)]
    device_name: Option<String>,

    /// List all devices visible to a transport and exit
    #[clap(long)]
    list_devices: bool,

    /// Path to TOML configuration file
    #[clap(required_unless_present = "list_devices")]
    config: Option<PathBuf>,
}

#[derive(Clone, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
enum TransportProtocol {
    Usb,
    Ble,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    brightness: Brightness,

    #[serde(rename = "message")]
    messages: Vec<Message>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    blink: bool,

    #[serde(default)]
    border: bool,

    #[serde(default)]
    speed: Speed,

    #[serde(default)]
    mode: Mode,

    #[serde(flatten)]
    content: Content,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, untagged)]
enum Content {
    Text { text: String },
    Bitstring { bitstring: String },
    BitmapBase64 { width: u32, bitmap_base64: String },
    BitmapFile { width: u32, bitmap_file: PathBuf },
    ImageFile { img_file: PathBuf },
    GifFile { gif_file: PathBuf },
}

fn main() -> Result<()> {
    let mut args = Args::parse();

    if args.list_devices {
        return list_devices(&args.transport);
    }

    let payload = generate_payload(&mut args)?;

    write_payload(&args.transport, Option::from(&args.device_name), payload)
}

fn list_devices(transport: &TransportProtocol) -> Result<()> {
    let devices = match transport {
        TransportProtocol::Usb => UsbDevice::list_all(),
        TransportProtocol::Ble => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async { BleDevice::list_all().await }),
    }?;

    eprintln!(
        "found {} {} devices",
        devices.len(),
        transport.to_possible_value().unwrap().get_name(),
    );
    for device in devices {
        println!("- {device}");
    }

    Ok(())
}

fn generate_payload(args: &mut Args) -> Result<PayloadBuffer> {
    const DISPLAY_HEIGHT: u32 = 11;
    const DISPLAY_WIDTH: u32 = 44;

    let config_path = args.config.take().unwrap_or_default();
    let config = fs::read_to_string(&config_path)
        .with_context(|| format!("load config: {config_path:?}"))?;
    let config: Config = {
        let extension = args
            .format
            .as_deref()
            .map(AsRef::as_ref)
            .or(config_path.extension())
            .context("missing file extension for config file")?;
        match extension.to_str().unwrap_or_default() {
            "json" => serde_json::from_str(&config).context("parse config")?,
            "toml" => toml::from_str(&config).context("parse config")?,
            _ => anyhow::bail!("unsupported config file extension: {extension:?}"),
        }
    };

    check_message_count(config.messages.len())?;

    let mut payload = PayloadBuffer::new();
    payload.set_brightness(config.brightness);

    for message in config.messages {
        let mut style = Style::default();
        if message.blink {
            style = style.blink();
        }
        if message.border {
            style = style.border();
        }
        style = style.speed(message.speed).mode(message.mode);
        match message.content {
            Content::Text { text } => {
                let text = Text::new(
                    &text,
                    Point::new(0, 8),
                    U8g2TextStyle::new(u8g2_font_lucasfont_alternate_tf, BinaryColor::On),
                );
                payload.add_message_drawable(style, &text);
            }
            Content::Bitstring { bitstring } => {
                let lines: Vec<_> = bitstring.trim().lines().collect();

                anyhow::ensure!(
                    lines.len() == DISPLAY_HEIGHT as usize,
                    "expected {} lines in bitstring, found {} lines",
                    DISPLAY_HEIGHT,
                    lines.len()
                );
                let width = lines[0].len();
                if lines.iter().any(|l| l.len() != width) {
                    anyhow::bail!(
                        "lines should have the same length, got: {:?}",
                        lines.iter().map(|l| l.len()).collect::<Vec<_>>()
                    );
                }
                let mut buffer = payload.add_message(style, width.div_ceil(8));

                for (y, line) in lines.iter().enumerate() {
                    for (x, c) in line.chars().enumerate() {
                        match c {
                            '_' => {
                                // off
                            }
                            'X' => {
                                Pixel(
                                    Point::new(x.try_into().unwrap(), y.try_into().unwrap()),
                                    BinaryColor::On,
                                )
                                .draw(&mut buffer)
                                .unwrap();
                            }
                            _ => anyhow::bail!("invalid bit value for bit ({x}, {y}): {c:?}"),
                        }
                    }
                }
            }
            Content::BitmapBase64 {
                width,
                bitmap_base64: bitmap,
            } => {
                let data = if bitmap.ends_with('=') {
                    base64::engine::general_purpose::STANDARD
                } else {
                    base64::engine::general_purpose::STANDARD_NO_PAD
                }
                .decode(bitmap)
                .context("decode bitmap")?;
                check_bitmap_size(&data, width, DISPLAY_HEIGHT)?;
                let image_raw = ImageRawLE::<BinaryColor>::new(&data, width);
                let image = Image::new(&image_raw, Point::zero());
                payload.add_message_drawable(style, &image);
            }
            Content::BitmapFile { width, bitmap_file } => {
                let data = fs::read(bitmap_file).context("load bitmap")?;
                check_bitmap_size(&data, width, DISPLAY_HEIGHT)?;
                let image_raw = ImageRawLE::<BinaryColor>::new(&data, width);
                let image = Image::new(&image_raw, Point::zero());
                payload.add_message_drawable(style, &image);
            }
            Content::ImageFile { img_file } => {
                let img_reader = ImageReader::open(img_file)?;
                let img = img_reader
                    .decode()?
                    .resize(u32::MAX, DISPLAY_HEIGHT, FilterType::Nearest)
                    .into_luma8();
                let (width, height) = img.dimensions();
                let mut buffer = payload.add_message(style, width.div_ceil(8) as usize);
                for y in 0..height {
                    for x in 0..width {
                        if img.get_pixel(x, y).0 > [31] {
                            Pixel(Point::new(x.try_into()?, y.try_into()?), BinaryColor::On)
                                .draw(&mut buffer)?;
                        }
                    }
                }
            }
            Content::GifFile { gif_file } => {
                let file_in = BufReader::new(fs::File::open(gif_file)?);
                let frames = GifDecoder::new(file_in)?
                    .into_frames()
                    .collect_frames()
                    .context("decode gif")?;

                let frame_count = frames.len();
                let (width, height) = frames
                    .first()
                    .context("gif file has no frames")?
                    .buffer()
                    .dimensions();
                if height != DISPLAY_HEIGHT || width != DISPLAY_WIDTH {
                    anyhow::bail!("Expected {DISPLAY_WIDTH}x{DISPLAY_HEIGHT} pixel gif file");
                }

                let mut buffer = payload.add_message(
                    style,
                    ((DISPLAY_WIDTH as usize + 4) * frame_count).div_ceil(8),
                );

                for (i, frame) in frames.iter().enumerate() {
                    let buf = frame.buffer();
                    for y in 0..DISPLAY_HEIGHT {
                        for x in 0..DISPLAY_WIDTH {
                            if buf.get_pixel(x, y).to_luma().0 > [31] {
                                Pixel(
                                    Point::new(
                                        (x as usize + i * (DISPLAY_WIDTH as usize + 4))
                                            .try_into()?,
                                        y.try_into()?,
                                    ),
                                    BinaryColor::On,
                                )
                                .draw(&mut buffer)?;
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(payload)
}

// Rejects bitmaps whose rows would be drawn below the display, which panics in the payload buffer.
fn check_bitmap_size(data: &[u8], width: u32, max_height: u32) -> Result<()> {
    let rows = data
        .len()
        .checked_div(width.div_ceil(8) as usize)
        .unwrap_or(0);
    anyhow::ensure!(
        rows <= max_height as usize,
        "bitmap is {rows} rows tall at width {width}, but the display is only {max_height} rows tall"
    );
    Ok(())
}

// Rejects configs with more messages than the badge can hold, which panics in the payload buffer.
fn check_message_count(count: usize) -> Result<()> {
    const MAX_MESSAGES: usize = 8;
    anyhow::ensure!(
        count <= MAX_MESSAGES,
        "the badge holds at most {MAX_MESSAGES} messages, but the config has {count}"
    );
    Ok(())
}

fn write_payload(
    transport: &TransportProtocol,
    device_name: Option<&String>,
    payload: PayloadBuffer,
) -> Result<(), anyhow::Error> {
    match transport {
        TransportProtocol::Usb => UsbDevice::single()?.write(payload),
        TransportProtocol::Ble => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                BleDevice::single(device_name.map(String::as_str))
                    .await?
                    .write(payload)
                    .await
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::check_bitmap_size;

    #[test]
    fn bitmap_fitting_the_display_is_accepted() {
        assert!(check_bitmap_size(&[0; 11], 8, 11).is_ok());
        assert!(check_bitmap_size(&[0; 22], 16, 11).is_ok());
        // A partial trailing row is not drawn, so it does not count.
        assert!(check_bitmap_size(&[0; 23], 16, 11).is_ok());
        assert!(check_bitmap_size(&[0; 4], 0, 11).is_ok());
    }

    #[test]
    fn bitmap_taller_than_the_display_is_rejected() {
        assert!(check_bitmap_size(&[0; 12], 8, 11).is_err());
        assert!(check_bitmap_size(&[0; 24], 9, 11).is_err());
    }

    fn payload_for_messages(count: usize) -> anyhow::Result<super::PayloadBuffer> {
        let config = "[[message]]\ntext = \"Hi\"\n".repeat(count);
        let path = std::env::temp_dir().join(format!(
            "badgemagic-{}-{count}-messages.toml",
            std::process::id()
        ));
        std::fs::write(&path, config).unwrap();
        let mut args = super::Args {
            format: None,
            transport: super::TransportProtocol::Usb,
            device_name: None,
            list_devices: false,
            config: Some(path.clone()),
        };
        let payload = super::generate_payload(&mut args);
        std::fs::remove_file(path).unwrap();
        payload
    }

    #[test]
    fn eight_messages_are_accepted() {
        assert!(payload_for_messages(8).is_ok());
    }

    #[test]
    fn more_than_eight_messages_are_rejected() {
        let err = payload_for_messages(9).err().expect("9 messages must fail");
        assert!(err.to_string().contains("at most 8 messages"), "{err}");
    }
}
