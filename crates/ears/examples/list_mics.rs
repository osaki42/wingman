//! List input devices with interface type: `cargo run -p wingman-ears --example list_mics`
use cpal::traits::{DeviceTrait, HostTrait};
fn main() {
    let host = cpal::default_host();
    let def = host.default_input_device().and_then(|d| d.description().ok()).map(|d| d.name().to_string());
    println!("default: {def:?}");
    for d in host.input_devices().unwrap() {
        match d.description() {
            Ok(x) => println!("{:?}  {:?}  rate={:?}", x.name(), x.interface_type(), d.default_input_config().map(|c| c.sample_rate()).ok()),
            Err(e) => println!("err {e}"),
        }
    }
}
