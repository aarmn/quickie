//! Linux-only: BLE "wake-up" advertisement via BlueZ.
//!
//! Android only starts advertising its Quick Share receiver over mDNS once it
//! sees a nearby device emitting this advertisement (service UUID 0xFE2C), so
//! running it while discovering makes phones show up far more reliably.

use bluer::adv::{Advertisement, Type};
use tokio_util::sync::CancellationToken;

/// Service data for UUID 0xFE2C announcing "a device nearby wants to share".
const SERVICE_DATA: [u8; 24] = [
    0xfc, 0x12, 0x8e, 0x01, 0x42, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xbf, 0x2d,
    0x5b, 0xa0, 0xe1, 0xd8, 0x75, 0x24, 0xca, 0x00,
];

fn sharing_uuid() -> uuid::Uuid {
    uuid::Uuid::from_u128(0x0000fe2c_0000_1000_8000_00805f9b34fb)
}

/// Advertise until `cancel` fires. Fails if there is no powered Bluetooth adapter.
pub async fn advertise_wakeup(cancel: CancellationToken) -> crate::Result<()> {
    let err = |e: bluer::Error| crate::Error::Other(format!("Bluetooth: {e}"));
    let session = bluer::Session::new().await.map_err(err)?;
    let adapter = session.default_adapter().await.map_err(err)?;
    if !adapter.is_powered().await.map_err(err)? {
        return Err(crate::Error::Other(
            "Bluetooth adapter is powered off".into(),
        ));
    }
    let adv = Advertisement {
        advertisement_type: Type::Broadcast,
        service_data: [(sharing_uuid(), SERVICE_DATA.to_vec())].into(),
        // Fast advertising: phones (Samsung especially) notice it much sooner.
        min_interval: Some(std::time::Duration::from_millis(100)),
        max_interval: Some(std::time::Duration::from_millis(150)),
        ..Default::default()
    };
    let _handle = adapter.advertise(adv).await.map_err(err)?;
    tracing::debug!("BLE wake-up advertisement running on {}", adapter.name());
    cancel.cancelled().await;
    Ok(())
}
