use embassy_nrf::saadc::Saadc;
use embassy_time::{Duration, Instant};

use super::{AdcState, AnalogEventType};
use crate::event::{Axis, AxisEvent, AxisValType, Event};
use crate::input_device::InputDevice;

pub struct NrfAdc<'a, const PIN_NUM: usize, const EVENT_NUM: usize> {
    saadc: Saadc<'a, PIN_NUM>,
    charge_input: Option<(embassy_nrf::gpio::Input<'a>, bool)>,
    polling_interval: Duration,
    light_sleep: Option<Duration>,
    buf: [[i16; PIN_NUM]; 2], // double buffer for waking up
    event_type: [AnalogEventType; EVENT_NUM],
    event_state: u8,
    channel_state: u8,
    buf_state: bool,
    adc_state: AdcState,
    active_instant: Instant,
}

/// SCALE = (GAIN/REFERENCE) * 2(RESOLUTION)
/// Single-ended or positive differential support
impl<'a, const PIN_NUM: usize, const EVENT_NUM: usize> NrfAdc<'a, PIN_NUM, EVENT_NUM> {
    pub fn new(
        saadc: Saadc<'a, PIN_NUM>,
        event_type: [AnalogEventType; EVENT_NUM],
        polling_interval: Duration,
        light_sleep: Option<Duration>,
    ) -> Self {
        Self {
            saadc,
            charge_input: None,
            polling_interval,
            event_type,
            light_sleep,
            buf: [[0; PIN_NUM]; 2],
            event_state: 0,
            channel_state: 0,
            buf_state: false,
            adc_state: AdcState::LightSleep,
            active_instant: Instant::MIN,
        }
    }

    pub fn with_charge_input(mut self, pin: embassy_nrf::gpio::Input<'a>, low_active: bool) -> Self {
        self.charge_input = Some((pin, low_active));
        self
    }

    // Average only dedicated battery channels. Keep joystick timing unchanged.
    async fn sample_buffer(&mut self, index: usize) {
        let buf = &mut self.buf[index];
        self.saadc.sample(buf).await;
        if matches!(self.event_type.as_slice(), [AnalogEventType::Battery]) {
            let mut sum = i32::from(buf[0]);
            for _ in 1..8 {
                self.saadc.sample(buf).await;
                sum += i32::from(buf[0]);
            }
            buf[0] = ((sum + 4) / 8) as i16;
        }
    }
}

impl<'a, const PIN_NUM: usize, const EVENT_NUM: usize> InputDevice for NrfAdc<'a, PIN_NUM, EVENT_NUM> {
    async fn read_event(&mut self) -> Event {
        if self.active_instant == Instant::MIN {
            // filling for the first polling
            self.sample_buffer(1).await;
            self.active_instant = Instant::now();
        } else {
            if matches!(self.event_type.as_slice(), [AnalogEventType::Battery]) {
                use crate::input_device::battery::BATTERY_SLEEP;
                use embassy_futures::select::{Either, select};
                // Only pause a dedicated battery ADC. A joystick must stay responsive.
                let timer = embassy_time::Timer::after(self.polling_interval);
                if let Either::First(true) = select(BATTERY_SLEEP.wait(), timer).await {
                    while BATTERY_SLEEP.wait().await {}
                }
            } else if let Some(light_sleep) = self.light_sleep {
                if self.adc_state == AdcState::LightSleep {
                    embassy_time::Timer::after(light_sleep).await;
                } else {
                    embassy_time::Timer::after(self.polling_interval).await;
                }
            } else {
                embassy_time::Timer::after(self.polling_interval).await;
            }
        }

        if self.active_instant.elapsed().as_millis() > 1200 {
            self.adc_state = AdcState::LightSleep; // sleep :)
        }

        if self.event_state == EVENT_NUM as u8 {
            if self.channel_state != PIN_NUM as u8 {
                error!("NrfAdc's pin size and event's required is mismatch");
            }
            self.buf_state = !self.buf_state;
            self.sample_buffer(usize::from(!self.buf_state)).await;
            for (a, b) in self.buf[0].iter().zip(self.buf[1].iter()) {
                if i16::abs(a - b) > 150 {
                    debug!("ADC Active");
                    self.adc_state = AdcState::Active;
                    self.active_instant = Instant::now();
                    break;
                }
            }
            self.channel_state = 0;
            self.event_state = 0;
        }

        let buf = if self.buf_state { &self.buf[0] } else { &self.buf[1] };

        let ret_e = match self.event_type[self.event_state as usize] {
            AnalogEventType::Joystick(sz) => {
                let mut e = [
                    AxisEvent {
                        typ: AxisValType::Rel,
                        axis: Axis::X,
                        value: 0,
                    },
                    AxisEvent {
                        typ: AxisValType::Rel,
                        axis: Axis::Y,
                        value: 0,
                    },
                    AxisEvent {
                        typ: AxisValType::Rel,
                        axis: Axis::Z,
                        value: 0,
                    },
                ];
                if sz > 3 || sz == 0 {
                    error!("Joystick with more than 3 dimensions or empty is not supported. Skip this event");
                } else {
                    for i in 0..core::cmp::min(sz, 2) {
                        e[i as usize].value = (buf[self.channel_state as usize] + i16::MIN / 2).saturating_mul(2);
                        self.channel_state += 1;
                    }
                }
                Event::Joystick(e)
            }
            AnalogEventType::Battery => {
                let sample = buf[self.channel_state as usize].max(0) as u16;
                let charging = self.charge_input.as_ref().is_some_and(|(pin, low)| pin.is_low() == *low);
                let e = Event::Battery(crate::input_device::battery::battery_sample(sample, charging));
                self.channel_state += 1;
                e
            }
        };
        self.event_state += 1;
        ret_e
    }
}
