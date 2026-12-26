//! Prints paired devices with addresses masked. With a name, asks that device
//! ten times whether it is there, the way Lock.IT does for a trusted one.
#![allow(dead_code)]
#[path = "../src/bluetooth.rs"]
mod bluetooth;
fn main() {
    for round in 0..3 {
        let t = std::time::Instant::now();
        match bluetooth::paired_devices() {
            Ok(list) => {
                println!("query {round}: {} devices in {:?}", list.len(), t.elapsed());
                for d in list.iter().filter(|_| round == 0) {
                    let tails: Vec<&str> = d.addresses.iter().map(|a| &a[12..]).collect();
                    println!(
                        "  {} connected={} classic={} le={} {}",
                        tails.join("+"),
                        d.connected,
                        d.classic_id.is_some(),
                        d.low_energy_id.is_some(),
                        d.name
                    );
                }
            }
            Err(e) => println!("query failed: {e}"),
        }
    }
    let Some(name) = std::env::args().nth(1) else {
        return;
    };
    let list = bluetooth::paired_devices().expect("list");
    let device = list
        .iter()
        .find(|d| d.name == name)
        .expect("no paired device with that name");
    for _ in 0..10 {
        let t = std::time::Instant::now();
        println!(
            "answers={} in {:.1?}",
            bluetooth::answers(device),
            t.elapsed()
        );
        std::thread::sleep(std::time::Duration::from_secs(3));
    }
}
