fn main() {
    // ── 读取 cfg.toml 配置 ───────────────────────────────────────────
    emit_cfg_env();

    // ── 链接器设置 ──────────────────────────────────────────────────
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("riscv32") || target.contains("xtensa") {
        linker_be_nice();
        println!("cargo:rustc-link-arg=-Tlinkall.x");
    }
}

/// 从 cfg.toml 读取配置并通过 cargo:rustc-env 注入编译环境变量。
///
/// 如果 cfg.toml 不存在则打印警告，源代码中的 option_env!() 回退默认值。
fn emit_cfg_env() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    let cfg_path = std::path::Path::new(&manifest_dir).join("cfg.toml");

    if !cfg_path.exists() {
        eprintln!(
            "cargo:warning=cfg.toml not found at {}, using default configuration values",
            cfg_path.display()
        );
        return;
    }

    let content = match std::fs::read_to_string(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cargo:warning=Failed to read cfg.toml: {e}, using defaults");
            return;
        }
    };

    let table: toml::Value = match toml::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cargo:warning=Failed to parse cfg.toml: {e}, using defaults");
            return;
        }
    };

    // [wifi] section
    if let Some(wifi) = table.get("wifi").and_then(|v| v.as_table()) {
        if let Some(ssid) = wifi.get("ssid").and_then(|v| v.as_str()) {
            println!("cargo:rustc-env=LIGHTGATE_WIFI_SSID={}", ssid);
        }
        if let Some(password) = wifi.get("password").and_then(|v| v.as_str()) {
            println!("cargo:rustc-env=LIGHTGATE_WIFI_PASS={}", password);
        }
    }

    // [mqtt] section
    if let Some(mqtt) = table.get("mqtt").and_then(|v| v.as_table()) {
        if let Some(broker) = mqtt.get("broker").and_then(|v| v.as_str()) {
            println!("cargo:rustc-env=LIGHTGATE_BROKER_HOST={}", broker);
        }
        if let Some(port) = mqtt.get("port").and_then(|v| v.as_integer()) {
            println!("cargo:rustc-env=LIGHTGATE_BROKER_PORT={}", port);
        }
        if let Some(nonce) = mqtt.get("client_nonce").and_then(|v| v.as_str()) {
            println!("cargo:rustc-env=LIGHTGATE_DEVICE_NONCE={}", nonce);
        }
    }
}

fn linker_be_nice() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        let kind = &args[1];
        let what = &args[2];

        match kind.as_str() {
            "undefined-symbol" => match what.as_str() {
                what if what.starts_with("_defmt_") => {
                    eprintln!();
                    eprintln!(
                        "💡 `defmt` not found - make sure `defmt.x` is added as a linker script and you have included `use defmt_rtt as _;`"
                    );
                    eprintln!();
                }
                "_stack_start" => {
                    eprintln!();
                    eprintln!("💡 Is the linker script `linkall.x` missing?");
                    eprintln!();
                }
                what if what.starts_with("esp_rtos_") => {
                    eprintln!();
                    eprintln!(
                        "💡 `esp-radio` has no scheduler enabled. Make sure you have initialized `esp-rtos` or provided an external scheduler."
                    );
                    eprintln!();
                }
                "embedded_test_linker_file_not_added_to_rustflags" => {
                    eprintln!();
                    eprintln!(
                        "💡 `embedded-test` not found - make sure `embedded-test.x` is added as a linker script for tests"
                    );
                    eprintln!();
                }
                "free"
                | "malloc"
                | "calloc"
                | "get_free_internal_heap_size"
                | "malloc_internal"
                | "realloc_internal"
                | "calloc_internal"
                | "free_internal" => {
                    eprintln!();
                    eprintln!(
                        "💡 Did you forget the `esp-alloc` dependency or didn't enable the `compat` feature on it?"
                    );
                    eprintln!();
                }
                _ => (),
            },
            // we don't have anything helpful for "missing-lib" yet
            _ => {
                std::process::exit(1);
            }
        }

        std::process::exit(0);
    }

    println!(
        "cargo:rustc-link-arg=--error-handling-script={}",
        std::env::current_exe().unwrap().display()
    );
}
