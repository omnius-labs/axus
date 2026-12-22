use std::{collections::HashMap, time::Duration};

use once_cell::sync::Lazy;
use rupnp::ssdp::{SearchTarget, URN};
use tokio_stream::StreamExt;

use crate::prelude::*;

static URNS: Lazy<Vec<URN>> = Lazy::new(|| {
    vec![
        URN::service("schemas-upnp-org", "WANIPConnection", 1),
        URN::service("schemas-upnp-org", "WANPPPConnection", 1),
    ]
});

pub struct UpnpClient;

impl UpnpClient {
    pub async fn add_port_mapping(protocol: &str, external_port: u16, internal_port: u16, description: &str) -> Result<()> {
        let internal_ip = local_ip_address::local_ip()?.to_string();
        for urn in URNS.iter() {
            let name = "AddPortMapping";
            let args = format!(
                r#"\
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
<s:Body>
 <u:{name} xmlns:u="{urn}">
  <NewRemoteHost></NewRemoteHost>
  <NewExternalPort>{external_port}</NewExternalPort>
  <NewProtocol>{protocol}</NewProtocol>
  <NewInternalPort>{internal_port}</NewInternalPort>
  <NewInternalClient>{internal_ip}</NewInternalClient>
  <NewEnabled>1</NewEnabled>
  <NewPortMappingDescription>{description}</NewPortMappingDescription>
  <NewLeaseDuration>0</NewLeaseDuration>
 </u:{name}>
</s:Body>
/s:Envelope>
"#
            );

            let res = Self::action(urn, name, args.as_str()).await;
            if res.is_err() {
                continue;
            }
            return Ok(());
        }

        Err(Error::new(ErrorKind::UpnpError).with_message("failed to add port mapping"))
    }

    pub async fn delete_port_mapping(protocol: &str, external_port: u16) -> Result<()> {
        for urn in URNS.iter() {
            let name = "DeletePortMapping";
            let args = format!(
                r#"\
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
<s:Body>
 <u:{name} xmlns:u="{urn}">
  <NewRemoteHost></NewRemoteHost>
  <NewExternalPort>{external_port}</NewExternalPort>
  <NewProtocol>{protocol}</NewProtocol>
 </u:{name}>
</s:Body>
/s:Envelope>
"#
            );

            let res = Self::action(urn, name, args.as_str()).await;
            if res.is_err() {
                continue;
            }
            return Ok(());
        }

        Err(Error::new(ErrorKind::UpnpError).with_message("failed to delete port mapping"))
    }

    pub async fn get_external_ip_address() -> Result<HashMap<String, String>> {
        for urn in URNS.iter() {
            let name = "GetExternalIPAddress";
            let args = format!(
                r#"\
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
<s:Body>
  <u:{name} xmlns:u="{urn}">
  </u:{name}>
</s:Body>
/s:Envelope>
"#
            );

            let res = Self::action(urn, name, args.as_str()).await;
            if res.is_err() {
                continue;
            }
            return Ok(res.unwrap());
        }

        Err(Error::new(ErrorKind::UpnpError).with_message("failed to get external ip address"))
    }

    async fn action(urn: &URN, name: &str, args: &str) -> Result<HashMap<String, String>> {
        let search_target = SearchTarget::URN(urn.clone());
        let devices = rupnp::discover(&search_target, Duration::from_secs(3), None).await?;
        let mut devices = std::pin::pin!(devices);

        while let Some(device) = devices.try_next().await? {
            let service = device.find_service(&urn.clone());
            if service.is_none() {
                continue;
            }
            let service = service.unwrap();

            let result = service.action(device.url(), name, args).await;
            if result.is_err() {
                continue;
            }

            return Ok(result.unwrap());
        }

        Err(Error::new(ErrorKind::UpnpError).with_message(format!("failed to UPnP action: {name}")))
    }
}
