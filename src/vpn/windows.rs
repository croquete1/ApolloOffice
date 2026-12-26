//! Windows TCP has no SO_BINDTODEVICE. Verify the IPv4 strong-host
//! policy, the specific WireGuard interface and its route to each peer.
use super::config::Network;
use anyhow::{ensure, Context, Result};
use socket2::Socket;
use std::net::Ipv4Addr;
use std::os::windows::io::AsRawSocket;
use windows_sys::Win32::{
    NetworkManagement::{
        IpHelper::{
            FreeMibTable, GetBestInterfaceEx, GetIfEntry2, GetIpInterfaceTable,
            GetUnicastIpAddressTable, IF_TYPE_PROP_VIRTUAL, MIB_IF_ROW2, MIB_IPINTERFACE_TABLE,
            MIB_UNICASTIPADDRESS_TABLE,
        },
        Ndis::{IfOperStatusUp, NET_IF_ADMIN_STATUS_UP},
    },
    Networking::WinSock::{
        getsockopt, setsockopt, IpDadStatePreferred, AF_INET, IN_ADDR, IN_ADDR_0, SOCKADDR_IN,
        SOL_SOCKET, SO_EXCLUSIVEADDRUSE,
    },
};

struct Table<T>(*mut T);

impl<T> Drop for Table<T> {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful IP Helper allocation.
        unsafe { FreeMibTable(self.0.cast()) }
    }
}

fn addresses(ip: Ipv4Addr) -> Result<u32> {
    let mut raw = std::ptr::null_mut::<MIB_UNICASTIPADDRESS_TABLE>();
    // SAFETY: raw is writable and the table is owned until our guard drops.
    ensure!(
        unsafe { GetUnicastIpAddressTable(AF_INET, &mut raw) } == 0 && !raw.is_null(),
        "VPN address table unavailable"
    );
    let table = Table(raw);
    // SAFETY: Win32 tables end in NumEntries naturally aligned rows. Use
    // the field's address, not the size of the variable-length struct.
    let rows = unsafe {
        std::slice::from_raw_parts(
        std::ptr::addr_of!((*table.0).Table).cast::<windows_sys::Win32::NetworkManagement::IpHelper::MIB_UNICASTIPADDRESS_ROW>(),
        (*table.0).NumEntries as usize)
    };
    let mut found = None;
    for row in rows {
        // SAFETY: GetUnicastIpAddressTable was restricted to AF_INET.
        let address = unsafe { row.Address.Ipv4 };
        if address.sin_family == AF_INET
            && unsafe { address.sin_addr.S_un.S_addr }.to_ne_bytes() == ip.octets()
        {
            ensure!(
                row.DadState == IpDadStatePreferred
                    && !row.SkipAsSource
                    && row.ValidLifetime > 0
                    && row.InterfaceIndex != 0
                    && found.is_none(),
                "unusable or ambiguous VPN address"
            );
            found = Some(row.InterfaceIndex);
        }
    }
    found.context("VPN address not assigned")
}

fn strong_host(index: u32) -> Result<()> {
    let mut raw = std::ptr::null_mut::<MIB_IPINTERFACE_TABLE>();
    // SAFETY: valid out parameter. IP Helper owns the variable-size table.
    ensure!(
        unsafe { GetIpInterfaceTable(AF_INET, &mut raw) } == 0 && !raw.is_null(),
        "IPv4 interface table unavailable"
    );
    let table = Table(raw);
    // SAFETY: rows are valid for the lifetime of the table guard above.
    let rows = unsafe {
        std::slice::from_raw_parts(
            std::ptr::addr_of!((*table.0).Table)
                .cast::<windows_sys::Win32::NetworkManagement::IpHelper::MIB_IPINTERFACE_ROW>(),
            (*table.0).NumEntries as usize,
        )
    };
    ensure!(
        rows.iter()
            .any(|r| r.InterfaceIndex == index && r.Connected)
            && rows.iter().all(|r| r.Family == AF_INET
                && !r.WeakHostReceive
                && !r.WeakHostSend
                && !r.ForwardingEnabled),
        "VPN requires strong IPv4 host policy and disabled forwarding"
    );
    Ok(())
}

fn text(field: &[u16]) -> Result<String> {
    let len = field
        .iter()
        .position(|v| *v == 0)
        .context("invalid interface name")?;
    Ok(String::from_utf16(&field[..len])?)
}

fn routed_via(peer: Ipv4Addr, index: u32) -> bool {
    let destination = SOCKADDR_IN {
        sin_family: AF_INET,
        sin_addr: IN_ADDR {
            S_un: IN_ADDR_0 {
                S_addr: u32::from_ne_bytes(peer.octets()),
            },
        },
        ..Default::default()
    };
    let mut selected = 0;
    // SAFETY: typed IPv4 sockaddr, valid index out parameter.
    let rc = unsafe { GetBestInterfaceEx(std::ptr::from_ref(&destination).cast(), &mut selected) };
    rc == 0 && selected == index
}

fn verified(net: &Network) -> Result<u32> {
    let index = addresses(*net.listener.ip())?;
    let mut adapter = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: zero-initialized row with the observed nonzero interface index.
    ensure!(
        unsafe { GetIfEntry2(&mut adapter) } == 0 && adapter.InterfaceIndex == index,
        "VPN interface unavailable"
    );
    let description = text(&adapter.Description)?;
    ensure!(
        adapter.Type == IF_TYPE_PROP_VIRTUAL
            && adapter.AdminStatus == NET_IF_ADMIN_STATUS_UP
            && adapter.OperStatus == IfOperStatusUp
            && text(&adapter.Alias)? == net.interface
            && (description == "WireGuard Tunnel"
                || description
                    .strip_prefix("WireGuard Tunnel #")
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))),
        "expected the specified WireGuard adapter"
    );
    strong_host(index)?;
    ensure!(
        net.peers.iter().all(|ip| routed_via(*ip, index)),
        "VPN peer route is ambiguous"
    );
    Ok(index)
}

pub(super) async fn inspect(net: &Network) -> Result<u32> {
    verified(net)
}
pub(super) fn current(net: &Network, index: u32) -> bool {
    verified(net).is_ok_and(|idx| idx == index)
}

pub(super) fn restrict(socket: &Socket, _: &Network) -> Result<()> {
    let fd = socket.as_raw_socket() as usize;
    let value = 1i32;
    let mut actual = 0i32;
    let mut len = std::mem::size_of::<i32>() as i32;
    // SAFETY: fd belongs to the socket, all option buffers are valid i32s.
    let ok = unsafe {
        setsockopt(
            fd,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            std::ptr::from_ref(&value).cast(),
            len,
        ) == 0
            && getsockopt(
                fd,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                std::ptr::from_mut(&mut actual).cast(),
                &mut len,
            ) == 0
    };
    ensure!(
        ok && actual != 0 && len == 4,
        "exclusive VPN socket bind unavailable"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loopback_is_not_an_authorized_tunnel() {
        let n = Network {
            listener: "127.0.0.1:8443".parse().unwrap(),
            interface: "wg0".into(),
            peers: Default::default(),
            instance: "fixture".into(),
        };
        let socket = Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        restrict(&socket, &n).unwrap();
        assert!(verified(&n).is_err());
    }
}
