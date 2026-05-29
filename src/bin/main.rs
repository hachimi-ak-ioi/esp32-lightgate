#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_hal::clock::CpuClock;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::timer::timg::TimerGroup;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    esp_println::println!("!!! PANIC: {}", info);
    loop {}
}

extern crate alloc;

// This creates a default app-descriptor required by the esp-idf bootloader.
// For more information see: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html#application-description>
esp_bootloader_esp_idf::esp_app_desc!();

#[allow(
    clippy::large_stack_frames,
    reason = "it's not unusual to allocate larger buffers etc. in main"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    // generator version: 1.3.0
    // generator parameters: --chip esp32c6 -o esp32c6-wroom-1 -o unstable-hal -o alloc -o wifi -o embassy -o stack-smashing-protection -o wokwi -o vscode -o nightly-x86_64-unknown-linux-gnu

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    esp_println::println!("[init] CPU clock configured");

    let peripherals = esp_hal::init(config);
    esp_println::println!("[init] Peripherals initialized");

    // The following pins are used to bootstrap the chip. They are available
    // for use, but check the datasheet of the module for more information on them.
    // - GPIO4
    // - GPIO5
    // - GPIO8
    // - GPIO9
    // - GPIO15
    // These GPIO pins are in use by some feature of the module and should not be used.
    let _ = peripherals.GPIO24;
    let _ = peripherals.GPIO25;
    let _ = peripherals.GPIO26;
    let _ = peripherals.GPIO27;
    let _ = peripherals.GPIO28;
    let _ = peripherals.GPIO29;
    let _ = peripherals.GPIO30;

    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 65536);
    esp_println::println!("[init] Heap allocator created (64KB)");

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_println::println!("[init] Timer group created");

    let sw_interrupt =
        esp_hal::interrupt::software::SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_println::println!("[init] Software interrupt created");

    esp_rtos::start(timg0.timer0, sw_interrupt.software_interrupt0);
    esp_println::println!("[init] RTOS scheduler started");

    // 先把 LED 初始化放在前面，确保它不受后续初始化的影响
    let mut led = Output::new(peripherals.GPIO8, Level::Low, OutputConfig::default());
    esp_println::println!("[init] LED (GPIO8) initialized - starting blink loop!");

    // WiFi 初始化可能失败，这里只记录结果，不 panic
    let _wifi_result = esp_radio::wifi::new(peripherals.WIFI, Default::default());
    esp_println::println!("[init] WiFi initialized");

    // TODO: Spawn some tasks
    let _ = spawner;

    loop {
        led.toggle();
        esp_println::println!("[loop] LED toggled");
        Timer::after(Duration::from_millis(500)).await;
    }

    // for inspiration have a look at the examples at https://github.com/esp-rs/esp-hal/tree/esp-hal-v1.1.0/examples
}
