use std::{fmt::Write, io, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const V5_START: u8 = 0xA5;
const V5_END: u8 = 0x15;
const V5_CONTROL_REQUEST: u16 = 0x4510;
const V5_CONTROL_RESPONSE: u16 = 0x1510;
const V5_CONTROL_HEARTBEAT: u16 = 0x4710;
const V5_FRAME_TYPE_SOLAR: u8 = 0x02;
const V5_HEADER_LEN: usize = 11;
const V5_RESPONSE_PAYLOAD_HEADER_LEN: usize = 14;
const V5_TRAILER_LEN: usize = 2;
const MAX_V5_PAYLOAD_LEN: usize = 1024;
const MODBUS_READ_HOLDING_REGISTERS: u8 = 0x03;

/// Connection settings for polling a Solarman V5 logger over TCP.
#[derive(Debug, Clone)]
pub struct LoggerConfig {
    pub host: String,
    pub port: u16,
    pub serial: Option<u32>,
    pub slave_id: u8,
    pub timeout: Duration,
}

/// Parsed Solarman V5 transport frame.
#[derive(Debug, PartialEq, Eq)]
pub struct V5Frame<'a> {
    pub control_code: u16,
    pub request_seq: u8,
    pub response_seq: u8,
    pub logger_serial: u32,
    pub payload: &'a [u8],
}

/// Decoded Solarman V5 Modbus holding-register response.
#[derive(Debug, PartialEq, Eq)]
pub struct V5ModbusResponse {
    pub logger_serial: u32,
    pub power_on_time: u32,
    pub registers: Vec<u16>,
}

/// Telemetry decoded from a Sofar G3 / ZCS Azzurro HYD inverter via Solarman V5.
#[derive(Debug, Clone, PartialEq)]
pub struct InverterMetrics {
    pub logger_uptime_seconds: u32,
    pub status: u16,
    pub ambient_temp_c: f64,
    pub radiator_temp_c: f64,
    pub grid_frequency_hz: f64,
    pub inverter_output_power_w: f64,
    pub grid_pcc_power_w: f64,
    pub grid_voltage_r_v: f64,
    pub grid_current_r_a: f64,
    pub pcc_current_r_a: f64,
    pub phase_s: Option<PhaseMetrics>,
    pub phase_t: Option<PhaseMetrics>,
    pub load_power_w: f64,
    pub pv1_voltage_v: f64,
    pub pv1_current_a: f64,
    pub pv1_power_w: f64,
    pub pv2_voltage_v: f64,
    pub pv2_current_a: f64,
    pub pv2_power_w: f64,
    pub battery_voltage_v: f64,
    pub battery_current_a: f64,
    pub battery_power_w: f64,
    pub battery_temp_c: f64,
    pub battery_soc_percent: f64,
    pub battery_soh_percent: f64,
    pub battery_cycles_total: u16,
    pub pv_energy_today_kwh: f64,
    pub pv_energy_total_kwh: f64,
    pub load_energy_today_kwh: f64,
    pub load_energy_total_kwh: f64,
    pub grid_import_today_kwh: f64,
    pub grid_import_total_kwh: f64,
    pub grid_export_today_kwh: f64,
    pub grid_export_total_kwh: f64,
    pub battery_charge_today_kwh: f64,
    pub battery_charge_total_kwh: f64,
    pub battery_discharge_today_kwh: f64,
    pub battery_discharge_total_kwh: f64,
}

/// Optional AC phase telemetry for three-phase inverter models.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhaseMetrics {
    pub voltage_v: f64,
    pub output_current_a: f64,
    pub pcc_current_a: f64,
}

/// Compute standard Modbus RTU CRC-16 (reflected polynomial `0xA001`).
pub fn crc16_modbus(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &byte in data {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xA001;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

/// Compute Solarman V5 frame checksum (wrapping sum of bytes).
pub fn v5_checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

/// Build a Solarman V5 TCP frame wrapping a Modbus RTU Read Holding Registers (`0x03`) request.
pub fn build_v5_read_request(
    logger_serial: u32,
    seq: u8,
    slave_id: u8,
    start_reg: u16,
    reg_count: u16,
) -> Vec<u8> {
    let start_bytes = start_reg.to_be_bytes();
    let count_bytes = reg_count.to_be_bytes();
    let mut modbus = [
        slave_id,
        MODBUS_READ_HOLDING_REGISTERS,
        start_bytes[0],
        start_bytes[1],
        count_bytes[0],
        count_bytes[1],
        0,
        0,
    ];
    let crc = crc16_modbus(&modbus[..6]).to_le_bytes();
    modbus[6] = crc[0];
    modbus[7] = crc[1];

    // Solarman V5 request payload: 15-byte control header + 8-byte Modbus RTU frame.
    let payload_len = 15 + modbus.len();
    let mut frame = Vec::with_capacity(V5_HEADER_LEN + payload_len + V5_TRAILER_LEN);
    frame.push(V5_START);
    frame.extend_from_slice(&(payload_len as u16).to_le_bytes());
    frame.extend_from_slice(&V5_CONTROL_REQUEST.to_le_bytes());
    frame.push(seq);
    frame.push(0x00);
    frame.extend_from_slice(&logger_serial.to_le_bytes());

    frame.push(V5_FRAME_TYPE_SOLAR);
    frame.extend_from_slice(&[0u8; 14]);
    frame.extend_from_slice(&modbus);

    let checksum = v5_checksum(&frame[1..]);
    frame.push(checksum);
    frame.push(V5_END);
    frame
}

/// Parse and validate a complete Solarman V5 frame buffer.
pub fn parse_v5_frame(buf: &[u8]) -> io::Result<V5Frame<'_>> {
    if buf.len() < V5_HEADER_LEN + V5_TRAILER_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Solarman V5 frame too short: {} bytes", buf.len()),
        ));
    }
    if buf[0] != V5_START {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid V5 start byte: 0x{:02x}", buf[0]),
        ));
    }
    if buf[buf.len() - 1] != V5_END {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid V5 end byte: 0x{:02x}", buf[buf.len() - 1]),
        ));
    }

    let payload_len = usize::from(u16::from_le_bytes([buf[1], buf[2]]));
    let expected_len = V5_HEADER_LEN + payload_len + V5_TRAILER_LEN;
    if buf.len() != expected_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "V5 frame length mismatch: got {} bytes, expected {expected_len}",
                buf.len()
            ),
        ));
    }

    let expected_checksum = v5_checksum(&buf[1..buf.len() - 2]);
    let actual_checksum = buf[buf.len() - 2];
    if actual_checksum != expected_checksum {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "V5 checksum mismatch: got 0x{actual_checksum:02x}, expected 0x{expected_checksum:02x}"
            ),
        ));
    }

    Ok(V5Frame {
        control_code: u16::from_le_bytes([buf[3], buf[4]]),
        request_seq: buf[5],
        response_seq: buf[6],
        logger_serial: u32::from_le_bytes([buf[7], buf[8], buf[9], buf[10]]),
        payload: &buf[V5_HEADER_LEN..V5_HEADER_LEN + payload_len],
    })
}

/// Extract and validate a Modbus RTU holding-register response from a Solarman V5 frame.
pub fn parse_modbus_read_response(
    frame: &V5Frame<'_>,
    expected_slave_id: u8,
    expected_count: u16,
) -> io::Result<V5ModbusResponse> {
    if frame.control_code != V5_CONTROL_RESPONSE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected V5 control code: 0x{:04x}", frame.control_code),
        ));
    }
    if frame.payload.len() < V5_RESPONSE_PAYLOAD_HEADER_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "V5 response payload too short: {} bytes",
                frame.payload.len()
            ),
        ));
    }

    let frame_type = frame.payload[0];
    if frame_type != V5_FRAME_TYPE_SOLAR {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected V5 frame type: 0x{frame_type:02x}"),
        ));
    }

    let status = frame.payload[1];
    if status != 0x01 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected V5 status byte: 0x{status:02x}"),
        ));
    }

    let power_on_time = u32::from_le_bytes([
        frame.payload[6],
        frame.payload[7],
        frame.payload[8],
        frame.payload[9],
    ]);
    let modbus = &frame.payload[V5_RESPONSE_PAYLOAD_HEADER_LEN..];

    if modbus.len() == 2 {
        return Err(io::Error::other(format!(
            "solarman logger error payload: {:02x}{:02x}",
            modbus[0], modbus[1]
        )));
    }
    if modbus.len() < 5 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Modbus RTU frame too short: {} bytes", modbus.len()),
        ));
    }

    let crc_offset = modbus.len() - 2;
    let actual_crc = u16::from_le_bytes([modbus[crc_offset], modbus[crc_offset + 1]]);
    let expected_crc = crc16_modbus(&modbus[..crc_offset]);
    if actual_crc != expected_crc {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Modbus CRC mismatch: got 0x{actual_crc:04x}, expected 0x{expected_crc:04x}"),
        ));
    }

    if modbus[0] != expected_slave_id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Modbus slave ID mismatch: got {}, expected {expected_slave_id}",
                modbus[0]
            ),
        ));
    }

    if modbus[1] == (MODBUS_READ_HOLDING_REGISTERS | 0x80) {
        return Err(io::Error::other(format!(
            "Modbus exception code: 0x{:02x}",
            modbus[2]
        )));
    }
    if modbus[1] != MODBUS_READ_HOLDING_REGISTERS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected Modbus function code: 0x{:02x}", modbus[1]),
        ));
    }

    let byte_count = usize::from(modbus[2]);
    let expected_bytes = usize::from(expected_count) * 2;
    if byte_count != expected_bytes || modbus.len() != 3 + byte_count + 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Modbus byte count mismatch: got {byte_count} (frame len {}), expected {expected_bytes}",
                modbus.len()
            ),
        ));
    }

    let registers = modbus[3..3 + byte_count]
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect();

    Ok(V5ModbusResponse {
        logger_serial: frame.logger_serial,
        power_on_time,
        registers,
    })
}

async fn with_timeout<T, F>(duration: Duration, fut: F) -> io::Result<T>
where
    F: std::future::Future<Output = io::Result<T>>,
{
    timeout(duration, fut).await.map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "Solarman logger operation timed out",
        )
    })?
}

async fn read_v5_frame(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut header = [0u8; V5_HEADER_LEN];
    stream.read_exact(&mut header).await?;
    if header[0] != V5_START {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid V5 start byte: 0x{:02x}", header[0]),
        ));
    }

    let payload_len = usize::from(u16::from_le_bytes([header[1], header[2]]));
    if payload_len > MAX_V5_PAYLOAD_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("V5 payload length {payload_len} exceeds limit"),
        ));
    }

    let mut buf = vec![0u8; V5_HEADER_LEN + payload_len + V5_TRAILER_LEN];
    buf[..V5_HEADER_LEN].copy_from_slice(&header);
    stream.read_exact(&mut buf[V5_HEADER_LEN..]).await?;
    parse_v5_frame(&buf)?;
    Ok(buf)
}

async fn exchange_v5_request(
    stream: &mut TcpStream,
    op_timeout: Duration,
    req: &[u8],
    expected_seq: u8,
) -> io::Result<Vec<u8>> {
    with_timeout(op_timeout, stream.write_all(req)).await?;

    for _ in 0..4 {
        let raw = with_timeout(op_timeout, read_v5_frame(stream)).await?;
        let frame = parse_v5_frame(&raw)?;
        if frame.control_code == V5_CONTROL_HEARTBEAT {
            continue;
        }
        if frame.control_code == V5_CONTROL_RESPONSE && frame.request_seq == expected_seq {
            return Ok(raw);
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "unexpected V5 response (ctrl=0x{:04x}, seq={}, expected={expected_seq})",
                frame.control_code, frame.request_seq
            ),
        ));
    }

    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "exceeded heartbeat skip limit waiting for V5 response",
    ))
}

fn next_seq(seq: &mut u8) -> u8 {
    let next = seq.wrapping_add(1);
    *seq = if next == 0 { 1 } else { next };
    *seq
}

async fn read_holding_registers(
    stream: &mut TcpStream,
    op_timeout: Duration,
    serial: u32,
    seq: &mut u8,
    slave_id: u8,
    start_reg: u16,
    count: u16,
) -> io::Result<V5ModbusResponse> {
    let req_seq = next_seq(seq);
    let req = build_v5_read_request(serial, req_seq, slave_id, start_reg, count);
    let raw = exchange_v5_request(stream, op_timeout, &req, req_seq).await?;
    let frame = parse_v5_frame(&raw)?;
    parse_modbus_read_response(&frame, slave_id, count)
}

async fn detect_serial(
    stream: &mut TcpStream,
    op_timeout: Duration,
    seq: &mut u8,
    slave_id: u8,
) -> io::Result<u32> {
    let req_seq = next_seq(seq);
    let req = build_v5_read_request(0, req_seq, slave_id, 0x0404, 1);
    let raw = exchange_v5_request(stream, op_timeout, &req, req_seq).await?;
    let frame = parse_v5_frame(&raw)?;
    if frame.logger_serial == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "logger did not report a serial number in V5 response",
        ));
    }
    Ok(frame.logger_serial)
}

fn u32_be(regs: &[u16], idx: usize) -> u32 {
    (u32::from(regs[idx]) << 16) | u32::from(regs[idx + 1])
}

impl InverterMetrics {
    /// Decode `InverterMetrics` from the five Sofar G3 / ZCS Azzurro register blocks.
    pub fn from_blocks(
        logger_uptime_seconds: u32,
        status_block: &[u16],
        grid_block: &[u16],
        dc_block: &[u16],
        battery_block: &[u16],
        energy_block: &[u16],
    ) -> io::Result<Self> {
        if status_block.len() < 40
            || grid_block.len() < 44
            || dc_block.len() < 6
            || battery_block.len() < 7
            || energy_block.len() < 24
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incomplete register block returned by inverter",
            ));
        }

        let phase_s = (grid_block[20] > 0).then(|| PhaseMetrics {
            voltage_v: f64::from(grid_block[20]) * 0.1,
            output_current_a: f64::from(grid_block[21]) * 0.01,
            pcc_current_a: f64::from(grid_block[25]) * 0.01,
        });
        let phase_t = (grid_block[31] > 0).then(|| PhaseMetrics {
            voltage_v: f64::from(grid_block[31]) * 0.1,
            output_current_a: f64::from(grid_block[32]) * 0.01,
            pcc_current_a: f64::from(grid_block[36]) * 0.01,
        });

        Ok(Self {
            logger_uptime_seconds,
            status: status_block[0],
            ambient_temp_c: f64::from(status_block[20] as i16),
            radiator_temp_c: f64::from(status_block[22] as i16),
            grid_frequency_hz: f64::from(grid_block[0]) * 0.01,
            inverter_output_power_w: f64::from(grid_block[1] as i16) * 10.0,
            grid_pcc_power_w: f64::from(grid_block[4] as i16) * 10.0,
            grid_voltage_r_v: f64::from(grid_block[9]) * 0.1,
            grid_current_r_a: f64::from(grid_block[10]) * 0.01,
            pcc_current_r_a: f64::from(grid_block[14]) * 0.01,
            phase_s,
            phase_t,
            load_power_w: f64::from(grid_block[43] as i16) * 10.0,
            pv1_voltage_v: f64::from(dc_block[0]) * 0.1,
            pv1_current_a: f64::from(dc_block[1]) * 0.01,
            pv1_power_w: f64::from(dc_block[2]) * 10.0,
            pv2_voltage_v: f64::from(dc_block[3]) * 0.1,
            pv2_current_a: f64::from(dc_block[4]) * 0.01,
            pv2_power_w: f64::from(dc_block[5]) * 10.0,
            battery_voltage_v: f64::from(battery_block[0]) * 0.1,
            battery_current_a: f64::from(battery_block[1] as i16) * 0.01,
            battery_power_w: f64::from(battery_block[2] as i16) * 10.0,
            battery_temp_c: f64::from(battery_block[3] as i16),
            battery_soc_percent: f64::from(battery_block[4]),
            battery_soh_percent: f64::from(battery_block[5]),
            battery_cycles_total: battery_block[6],
            pv_energy_today_kwh: f64::from(u32_be(energy_block, 0)) * 0.01,
            pv_energy_total_kwh: f64::from(u32_be(energy_block, 2)) * 0.1,
            load_energy_today_kwh: f64::from(u32_be(energy_block, 4)) * 0.01,
            load_energy_total_kwh: f64::from(u32_be(energy_block, 6)) * 0.1,
            grid_import_today_kwh: f64::from(u32_be(energy_block, 8)) * 0.01,
            grid_import_total_kwh: f64::from(u32_be(energy_block, 10)) * 0.1,
            grid_export_today_kwh: f64::from(u32_be(energy_block, 12)) * 0.01,
            grid_export_total_kwh: f64::from(u32_be(energy_block, 14)) * 0.1,
            battery_charge_today_kwh: f64::from(u32_be(energy_block, 16)) * 0.01,
            battery_charge_total_kwh: f64::from(u32_be(energy_block, 18)) * 0.1,
            battery_discharge_today_kwh: f64::from(u32_be(energy_block, 20)) * 0.01,
            battery_discharge_total_kwh: f64::from(u32_be(energy_block, 22)) * 0.1,
        })
    }

    /// Format decoded inverter metrics in Prometheus text exposition format (`0.0.4`).
    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(2048);

        write_metric_header(
            &mut out,
            "solarman_up",
            "Whether the last Solarman logger poll succeeded.",
            "gauge",
        );
        let _ = writeln!(out, "solarman_up 1");

        write_metric_header(
            &mut out,
            "solarman_logger_uptime_seconds",
            "Solarman logger power-on time in seconds.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_logger_uptime_seconds {}",
            self.logger_uptime_seconds
        );

        write_metric_header(
            &mut out,
            "solarman_inverter_status",
            "Raw inverter operating status code.",
            "gauge",
        );
        let _ = writeln!(out, "solarman_inverter_status {}", self.status);

        write_metric_header(
            &mut out,
            "solarman_inverter_temperature_celsius",
            "Inverter internal temperatures in degrees Celsius.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_inverter_temperature_celsius{{sensor=\"ambient\"}} {:.0}",
            self.ambient_temp_c
        );
        let _ = writeln!(
            out,
            "solarman_inverter_temperature_celsius{{sensor=\"radiator\"}} {:.0}",
            self.radiator_temp_c
        );

        write_metric_header(
            &mut out,
            "solarman_grid_frequency_hertz",
            "Grid AC frequency in hertz.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_grid_frequency_hertz {:.2}",
            self.grid_frequency_hz
        );

        write_metric_header(
            &mut out,
            "solarman_inverter_output_power_watts",
            "Total inverter active output power in watts.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_inverter_output_power_watts {:.0}",
            self.inverter_output_power_w
        );

        write_metric_header(
            &mut out,
            "solarman_grid_pcc_power_watts",
            "Total grid PCC active power in watts.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_grid_pcc_power_watts {:.0}",
            self.grid_pcc_power_w
        );

        write_metric_header(
            &mut out,
            "solarman_load_power_watts",
            "System load consumption power in watts.",
            "gauge",
        );
        let _ = writeln!(out, "solarman_load_power_watts {:.0}", self.load_power_w);

        write_metric_header(
            &mut out,
            "solarman_grid_voltage_volts",
            "Grid phase voltage in volts.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_grid_voltage_volts{{phase=\"R\"}} {:.1}",
            self.grid_voltage_r_v
        );
        if let Some(s) = self.phase_s {
            let _ = writeln!(
                out,
                "solarman_grid_voltage_volts{{phase=\"S\"}} {:.1}",
                s.voltage_v
            );
        }
        if let Some(t) = self.phase_t {
            let _ = writeln!(
                out,
                "solarman_grid_voltage_volts{{phase=\"T\"}} {:.1}",
                t.voltage_v
            );
        }

        write_metric_header(
            &mut out,
            "solarman_grid_output_current_amperes",
            "Inverter AC output current per phase in amperes.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_grid_output_current_amperes{{phase=\"R\"}} {:.2}",
            self.grid_current_r_a
        );
        if let Some(s) = self.phase_s {
            let _ = writeln!(
                out,
                "solarman_grid_output_current_amperes{{phase=\"S\"}} {:.2}",
                s.output_current_a
            );
        }
        if let Some(t) = self.phase_t {
            let _ = writeln!(
                out,
                "solarman_grid_output_current_amperes{{phase=\"T\"}} {:.2}",
                t.output_current_a
            );
        }

        write_metric_header(
            &mut out,
            "solarman_grid_pcc_current_amperes",
            "Grid PCC current per phase in amperes.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_grid_pcc_current_amperes{{phase=\"R\"}} {:.2}",
            self.pcc_current_r_a
        );
        if let Some(s) = self.phase_s {
            let _ = writeln!(
                out,
                "solarman_grid_pcc_current_amperes{{phase=\"S\"}} {:.2}",
                s.pcc_current_a
            );
        }
        if let Some(t) = self.phase_t {
            let _ = writeln!(
                out,
                "solarman_grid_pcc_current_amperes{{phase=\"T\"}} {:.2}",
                t.pcc_current_a
            );
        }

        write_metric_header(
            &mut out,
            "solarman_pv_voltage_volts",
            "PV string DC voltage in volts.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_pv_voltage_volts{{string=\"1\"}} {:.1}",
            self.pv1_voltage_v
        );
        let _ = writeln!(
            out,
            "solarman_pv_voltage_volts{{string=\"2\"}} {:.1}",
            self.pv2_voltage_v
        );

        write_metric_header(
            &mut out,
            "solarman_pv_current_amperes",
            "PV string DC current in amperes.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_pv_current_amperes{{string=\"1\"}} {:.2}",
            self.pv1_current_a
        );
        let _ = writeln!(
            out,
            "solarman_pv_current_amperes{{string=\"2\"}} {:.2}",
            self.pv2_current_a
        );

        write_metric_header(
            &mut out,
            "solarman_pv_power_watts",
            "PV string DC power in watts.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_pv_power_watts{{string=\"1\"}} {:.0}",
            self.pv1_power_w
        );
        let _ = writeln!(
            out,
            "solarman_pv_power_watts{{string=\"2\"}} {:.0}",
            self.pv2_power_w
        );

        write_metric_header(
            &mut out,
            "solarman_battery_voltage_volts",
            "Battery bank voltage in volts.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_battery_voltage_volts {:.1}",
            self.battery_voltage_v
        );

        write_metric_header(
            &mut out,
            "solarman_battery_current_amperes",
            "Battery bank current in amperes (signed).",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_battery_current_amperes {:.2}",
            self.battery_current_a
        );

        write_metric_header(
            &mut out,
            "solarman_battery_power_watts",
            "Battery bank power in watts (signed).",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_battery_power_watts {:.0}",
            self.battery_power_w
        );

        write_metric_header(
            &mut out,
            "solarman_battery_temperature_celsius",
            "Battery temperature in degrees Celsius.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_battery_temperature_celsius {:.0}",
            self.battery_temp_c
        );

        write_metric_header(
            &mut out,
            "solarman_battery_soc_percent",
            "Battery state of charge percentage.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_battery_soc_percent {:.0}",
            self.battery_soc_percent
        );

        write_metric_header(
            &mut out,
            "solarman_battery_soh_percent",
            "Battery state of health percentage.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_battery_soh_percent {:.0}",
            self.battery_soh_percent
        );

        write_metric_header(
            &mut out,
            "solarman_battery_cycles_total",
            "Battery charge/discharge cycle count.",
            "counter",
        );
        let _ = writeln!(
            out,
            "solarman_battery_cycles_total {}",
            self.battery_cycles_total
        );

        write_metric_header(
            &mut out,
            "solarman_pv_energy_today_kwh",
            "PV energy generated today in kilowatt-hours.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_pv_energy_today_kwh {:.2}",
            self.pv_energy_today_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_pv_energy_total_kwh",
            "Cumulative PV energy generated in kilowatt-hours.",
            "counter",
        );
        let _ = writeln!(
            out,
            "solarman_pv_energy_total_kwh {:.1}",
            self.pv_energy_total_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_load_energy_today_kwh",
            "Load energy consumed today in kilowatt-hours.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_load_energy_today_kwh {:.2}",
            self.load_energy_today_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_load_energy_total_kwh",
            "Cumulative load energy consumed in kilowatt-hours.",
            "counter",
        );
        let _ = writeln!(
            out,
            "solarman_load_energy_total_kwh {:.1}",
            self.load_energy_total_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_grid_import_energy_today_kwh",
            "Energy imported from grid today in kilowatt-hours.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_grid_import_energy_today_kwh {:.2}",
            self.grid_import_today_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_grid_import_energy_total_kwh",
            "Cumulative energy imported from grid in kilowatt-hours.",
            "counter",
        );
        let _ = writeln!(
            out,
            "solarman_grid_import_energy_total_kwh {:.1}",
            self.grid_import_total_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_grid_export_energy_today_kwh",
            "Energy exported to grid today in kilowatt-hours.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_grid_export_energy_today_kwh {:.2}",
            self.grid_export_today_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_grid_export_energy_total_kwh",
            "Cumulative energy exported to grid in kilowatt-hours.",
            "counter",
        );
        let _ = writeln!(
            out,
            "solarman_grid_export_energy_total_kwh {:.1}",
            self.grid_export_total_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_battery_charge_energy_today_kwh",
            "Battery energy charged today in kilowatt-hours.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_battery_charge_energy_today_kwh {:.2}",
            self.battery_charge_today_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_battery_charge_energy_total_kwh",
            "Cumulative battery energy charged in kilowatt-hours.",
            "counter",
        );
        let _ = writeln!(
            out,
            "solarman_battery_charge_energy_total_kwh {:.1}",
            self.battery_charge_total_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_battery_discharge_energy_today_kwh",
            "Battery energy discharged today in kilowatt-hours.",
            "gauge",
        );
        let _ = writeln!(
            out,
            "solarman_battery_discharge_energy_today_kwh {:.2}",
            self.battery_discharge_today_kwh
        );

        write_metric_header(
            &mut out,
            "solarman_battery_discharge_energy_total_kwh",
            "Cumulative battery energy discharged in kilowatt-hours.",
            "counter",
        );
        let _ = writeln!(
            out,
            "solarman_battery_discharge_energy_total_kwh {:.1}",
            self.battery_discharge_total_kwh
        );

        out
    }
}

fn write_metric_header(out: &mut String, name: &str, help: &str, kind: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

/// Connect to the Solarman V5 logger over TCP, auto-detect its serial if needed, and poll all metrics.
pub async fn poll_logger(
    config: &LoggerConfig,
    cached_serial: &mut Option<u32>,
) -> io::Result<InverterMetrics> {
    let mut stream = with_timeout(
        config.timeout,
        TcpStream::connect((config.host.as_str(), config.port)),
    )
    .await?;

    let mut seq = 0u8;
    let serial = match config.serial.or(*cached_serial) {
        Some(serial) => serial,
        None => {
            let detected =
                detect_serial(&mut stream, config.timeout, &mut seq, config.slave_id).await?;
            *cached_serial = Some(detected);
            detected
        }
    };

    let status_resp = read_holding_registers(
        &mut stream,
        config.timeout,
        serial,
        &mut seq,
        config.slave_id,
        0x0404,
        40,
    )
    .await?;
    let grid_resp = read_holding_registers(
        &mut stream,
        config.timeout,
        serial,
        &mut seq,
        config.slave_id,
        0x0484,
        44,
    )
    .await?;
    let dc_resp = read_holding_registers(
        &mut stream,
        config.timeout,
        serial,
        &mut seq,
        config.slave_id,
        0x0584,
        6,
    )
    .await?;
    let battery_resp = read_holding_registers(
        &mut stream,
        config.timeout,
        serial,
        &mut seq,
        config.slave_id,
        0x0604,
        7,
    )
    .await?;
    let energy_resp = read_holding_registers(
        &mut stream,
        config.timeout,
        serial,
        &mut seq,
        config.slave_id,
        0x0684,
        24,
    )
    .await?;

    InverterMetrics::from_blocks(
        energy_resp.power_on_time,
        &status_resp.registers,
        &grid_resp.registers,
        &dc_resp.registers,
        &battery_resp.registers,
        &energy_resp.registers,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex(hex: &str) -> Vec<u8> {
        assert_eq!(hex.len() % 2, 0);
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn modbus_crc16_matches_known_vector() {
        let req = [0x01, 0x03, 0x04, 0x00, 0x00, 0x14];
        assert_eq!(crc16_modbus(&req), 0xF544);
    }

    #[test]
    fn build_v5_read_request_formats_valid_frame() {
        let frame = build_v5_read_request(2_365_398_214, 1, 1, 0x0404, 40);
        assert_eq!(frame.len(), 36);
        let parsed = parse_v5_frame(&frame).unwrap();
        assert_eq!(parsed.control_code, V5_CONTROL_REQUEST);
        assert_eq!(parsed.request_seq, 1);
        assert_eq!(parsed.logger_serial, 2_365_398_214);
        assert_eq!(parsed.payload[0], V5_FRAME_TYPE_SOLAR);
        assert_eq!(&parsed.payload[15..21], &[1, 3, 0x04, 0x04, 0x00, 40]);
    }

    #[test]
    fn parses_real_captured_0x0400_response() {
        let raw = decode_hex(
            "a53b0010150144c61cfd8c020174cdcd38b6100000b52852320103280003ffc00581ffff0002000000000000000000000000000000000000000000000000000000000000da522015",
        );
        let frame = parse_v5_frame(&raw).unwrap();
        assert_eq!(frame.logger_serial, 2_365_398_214);
        assert_eq!(frame.request_seq, 1);
        assert_eq!(frame.response_seq, 0x44);

        let resp = parse_modbus_read_response(&frame, 1, 20).unwrap();
        assert_eq!(resp.logger_serial, 2_365_398_214);
        assert_eq!(resp.power_on_time, 4278);
        assert_eq!(resp.registers.len(), 20);
        assert_eq!(resp.registers[0], 3);
        assert_eq!(resp.registers[4], 2);
    }

    #[test]
    fn parses_real_serial_zero_probe_response() {
        let raw = decode_hex("a5100010150152c61cfd8c0201eccdcd382f110000b528523206005b15");
        let frame = parse_v5_frame(&raw).unwrap();
        assert_eq!(frame.logger_serial, 2_365_398_214);

        let err = parse_modbus_read_response(&frame, 1, 1).unwrap_err();
        assert!(err.to_string().contains("0600"));
    }

    #[test]
    fn rejects_corrupt_checksum_and_modbus_crc() {
        let mut bad_v5 = decode_hex(
            "a53b0010150144c61cfd8c020174cdcd38b6100000b52852320103280003ffc00581ffff0002000000000000000000000000000000000000000000000000000000000000da522015",
        );
        let last = bad_v5.len() - 2;
        bad_v5[last] ^= 0xFF;
        assert!(parse_v5_frame(&bad_v5).is_err());

        let mut bad_crc = decode_hex(
            "a53b0010150144c61cfd8c020174cdcd38b6100000b52852320103280003ffc00581ffff0002000000000000000000000000000000000000000000000000000000000000da522015",
        );
        let len = bad_crc.len();
        bad_crc[len - 3] ^= 0x01;
        bad_crc[len - 2] = v5_checksum(&bad_crc[1..len - 2]);
        let frame = parse_v5_frame(&bad_crc).unwrap();
        assert!(parse_modbus_read_response(&frame, 1, 20).is_err());
    }

    #[test]
    fn decodes_metrics_and_renders_prometheus() {
        let mut status = vec![0u16; 40];
        status[0] = 2;
        status[20] = 24;
        status[22] = 35;

        let mut grid = vec![0u16; 44];
        grid[0] = 5001;
        grid[1] = 32;
        grid[4] = (-15i16) as u16;
        grid[9] = 2243;
        grid[10] = 162;
        grid[14] = 195;
        grid[43] = 32;

        let dc = [1023, 958, 351, 33, 960, 21];
        let battery = [527, (-40i16) as u16, (-2i16) as u16, 18, 97, 99, 511];

        let mut energy = vec![0u16; 24];
        energy[0] = 0;
        energy[1] = 432;
        energy[2] = 1;
        energy[3] = 63062;
        energy[16] = 0;
        energy[17] = 162;
        energy[22] = 0;
        energy[23] = 57815;

        let metrics =
            InverterMetrics::from_blocks(4280, &status, &grid, &dc, &battery, &energy).unwrap();
        assert_eq!(metrics.grid_frequency_hz, 50.01);
        assert_eq!(metrics.grid_pcc_power_w, -150.0);
        assert_eq!(metrics.battery_current_a, -0.4);
        assert_eq!(metrics.battery_power_w, -20.0);
        assert!((metrics.pv_energy_total_kwh - 12859.8).abs() < 1e-9);
        assert!(metrics.phase_s.is_none());

        let prom = metrics.render_prometheus();
        assert!(prom.contains("solarman_up 1\n"));
        assert!(prom.contains("solarman_grid_frequency_hertz 50.01\n"));
        assert!(prom.contains("solarman_battery_current_amperes -0.40\n"));
        assert!(prom.contains("solarman_battery_power_watts -20\n"));
        assert!(prom.contains("solarman_pv_energy_today_kwh 4.32\n"));
        assert!(prom.contains("solarman_pv_energy_total_kwh 12859.8\n"));
        assert!(!prom.contains("phase=\"S\""));
    }
}
