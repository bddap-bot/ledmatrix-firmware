//! A USB MIDI 1.0 function: one embedded IN jack fed by a bulk OUT endpoint and one embedded
//! OUT jack read by a bulk IN endpoint, behind the Audio Control interface the class requires.

use usb_device::class_prelude::*;
use usb_device::Result;

const AUDIO: u8 = 0x01;
const AUDIO_CONTROL: u8 = 0x01;
const MIDI_STREAMING: u8 = 0x03;
const CS_INTERFACE: u8 = 0x24;
const CS_ENDPOINT: u8 = 0x25;
const HEADER: u8 = 0x01;
const MIDI_IN_JACK: u8 = 0x02;
const MIDI_OUT_JACK: u8 = 0x03;
const EMBEDDED: u8 = 0x01;
const EXTERNAL: u8 = 0x02;
const MS_GENERAL: u8 = 0x01;

const EMBEDDED_IN: u8 = 1;
const EXTERNAL_IN: u8 = 2;
const EMBEDDED_OUT: u8 = 3;
const EXTERNAL_OUT: u8 = 4;

/// Class-specific MIDI Streaming descriptors: header, four jacks, two 9-byte endpoints and
/// their two class-specific endpoint descriptors.
const MS_TOTAL: u16 = 7 + 6 + 6 + 9 + 9 + 9 + 5 + 9 + 5;

pub struct MidiPort<'a, B: UsbBus> {
    control: InterfaceNumber,
    streaming: InterfaceNumber,
    out_ep: EndpointOut<'a, B>,
    in_ep: EndpointIn<'a, B>,
}

impl<'a, B: UsbBus> MidiPort<'a, B> {
    pub fn new(alloc: &'a UsbBusAllocator<B>) -> Self {
        MidiPort {
            control: alloc.interface(),
            streaming: alloc.interface(),
            out_ep: alloc.bulk(64),
            in_ep: alloc.bulk(64),
        }
    }

    /// Event packets the host sent, a whole number of 4-byte packets.
    pub fn read(&mut self, buf: &mut [u8; 64]) -> Result<usize> {
        self.out_ep.read(buf)
    }

    pub fn write(&mut self, packets: &[u8]) -> Result<usize> {
        self.in_ep.write(packets)
    }
}

impl<B: UsbBus> UsbClass<B> for MidiPort<'_, B> {
    fn get_configuration_descriptors(&self, w: &mut DescriptorWriter) -> Result<()> {
        w.iad(self.control, 2, AUDIO, AUDIO_CONTROL, 0x00, None)?;
        w.interface(self.control, AUDIO, AUDIO_CONTROL, 0x00)?;
        // bcdADC 1.00, wTotalLength 9, one streaming interface.
        w.write(
            CS_INTERFACE,
            &[HEADER, 0x00, 0x01, 9, 0, 1, self.streaming.into()],
        )?;

        w.interface(self.streaming, AUDIO, MIDI_STREAMING, 0x00)?;
        let [lo, hi] = MS_TOTAL.to_le_bytes();
        w.write(CS_INTERFACE, &[HEADER, 0x00, 0x01, lo, hi])?;
        w.write(CS_INTERFACE, &[MIDI_IN_JACK, EMBEDDED, EMBEDDED_IN, 0])?;
        w.write(CS_INTERFACE, &[MIDI_IN_JACK, EXTERNAL, EXTERNAL_IN, 0])?;
        w.write(
            CS_INTERFACE,
            &[MIDI_OUT_JACK, EMBEDDED, EMBEDDED_OUT, 1, EXTERNAL_IN, 1, 0],
        )?;
        w.write(
            CS_INTERFACE,
            &[MIDI_OUT_JACK, EXTERNAL, EXTERNAL_OUT, 1, EMBEDDED_IN, 1, 0],
        )?;
        // Audio-class endpoint descriptors carry bRefresh and bSynchAddress, both 0.
        let audio_ep = |b: &mut [u8]| {
            b.get_mut(..2).ok_or(UsbError::BufferOverflow)?.fill(0);
            Ok(2)
        };
        w.endpoint_ex(&self.out_ep, audio_ep)?;
        w.write(CS_ENDPOINT, &[MS_GENERAL, 1, EMBEDDED_IN])?;
        w.endpoint_ex(&self.in_ep, audio_ep)?;
        w.write(CS_ENDPOINT, &[MS_GENERAL, 1, EMBEDDED_OUT])?;
        Ok(())
    }
}
