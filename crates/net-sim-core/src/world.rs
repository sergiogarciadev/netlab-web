use std::collections::{BTreeMap, HashMap};
use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::cable::{CableConfig, CableDirection, Endpoint, VirtualCable};
use crate::firewall::{FirewallAction, FirewallProtocol, VirtualFirewall};
use crate::host::VirtualHost;
use crate::packet::{CapturedPacket, PacketTap};
use crate::plugin::PluginRegistry;
use crate::plugins::register_builtin_plugins;
use crate::router::{RouteEntry, RouterInterface, VirtualRouter};
use crate::switch::{MacAddr, VirtualSwitch};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeKind {
    Host,
    Switch,
    Router,
    Firewall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeAnimationEvent {
    pub cable_id: String,
    pub direction: CableDirection,
    pub start_ms: u64,
    pub deliver_at_ms: u64,
    pub protocol: String,
    pub size: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DroppedPacketEvent {
    pub cable_id: String,
    pub from_node: String,
    pub to_node: String,
    pub protocol: String,
    pub reason: String,
    pub timestamp_ms: u64,
}

/// Top-level deterministic network simulation world.
pub struct NetworkWorld {
    pub now_ms: u64,
    pub hosts: BTreeMap<String, VirtualHost>,
    pub switches: BTreeMap<String, VirtualSwitch>,
    pub routers: BTreeMap<String, VirtualRouter>,
    pub firewalls: BTreeMap<String, VirtualFirewall>,
    pub cables: BTreeMap<String, VirtualCable>,
    /// Maps (node_id, port_id) -> cable_id for O(1) lookup when transmitting.
    port_to_cable: HashMap<(String, String), String>,
    next_mac_seq: u64,
    next_seed: u64,
    pub animation_events: Vec<EdgeAnimationEvent>,
    pub dropped_events: Vec<DroppedPacketEvent>,
    pub packet_tap: PacketTap,
    pub plugin_registry: PluginRegistry,
}

impl Default for NetworkWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkWorld {
    pub fn new() -> Self {
        let mut plugin_registry = PluginRegistry::new();
        register_builtin_plugins(&mut plugin_registry);
        Self {
            now_ms: 0,
            hosts: BTreeMap::new(),
            switches: BTreeMap::new(),
            routers: BTreeMap::new(),
            firewalls: BTreeMap::new(),
            cables: BTreeMap::new(),
            port_to_cable: HashMap::new(),
            next_mac_seq: 1,
            next_seed: 0xdead_beef_cafe_babe,
            animation_events: Vec::new(),
            dropped_events: Vec::new(),
            packet_tap: PacketTap::default(),
            plugin_registry,
        }
    }

    fn alloc_mac(&mut self) -> MacAddr {
        let seq = self.next_mac_seq;
        self.next_mac_seq += 1;
        let bytes = seq.to_be_bytes();
        // Locally administered unicast MAC: 02:00:xx:xx:xx:xx
        [0x02, 0x00, bytes[4], bytes[5], bytes[6], bytes[7]]
    }

    fn alloc_seed(&mut self) -> u64 {
        self.next_seed = self.next_seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        self.next_seed
    }

    pub fn add_host(&mut self, id: impl Into<String>, name: impl Into<String>) -> &mut VirtualHost {
        let id = id.into();
        let mac = self.alloc_mac();
        let host = VirtualHost::new(id.clone(), name, mac, self.now_ms);
        self.hosts.insert(id.clone(), host);
        self.hosts.get_mut(&id).unwrap()
    }

    pub fn add_switch(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
    ) -> &mut VirtualSwitch {
        let id = id.into();
        let sw = VirtualSwitch::new(id.clone(), name);
        self.switches.insert(id.clone(), sw);
        self.switches.get_mut(&id).unwrap()
    }

    pub fn add_router(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
    ) -> &mut VirtualRouter {
        let id = id.into();
        let router = VirtualRouter::new(id.clone(), name);
        self.routers.insert(id.clone(), router);
        self.routers.get_mut(&id).unwrap()
    }

    pub fn add_firewall(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
    ) -> &mut VirtualFirewall {
        let id = id.into();
        let fw = VirtualFirewall::new(id.clone(), name);
        self.firewalls.insert(id.clone(), fw);
        self.firewalls.get_mut(&id).unwrap()
    }

    pub fn remove_node(&mut self, node_id: &str) {
        self.hosts.remove(node_id);
        self.switches.remove(node_id);
        self.routers.remove(node_id);
        self.firewalls.remove(node_id);

        let attached_cables: Vec<String> = self
            .cables
            .iter()
            .filter(|(_, c)| c.end_a.node_id == node_id || c.end_b.node_id == node_id)
            .map(|(id, _)| id.clone())
            .collect();

        for cable_id in attached_cables {
            self.disconnect(&cable_id);
        }
    }

    pub fn rename_node(&mut self, node_id: &str, name: impl Into<String>) -> Result<(), String> {
        let name = name.into();
        if let Some(h) = self.hosts.get_mut(node_id) {
            h.name = name;
            Ok(())
        } else if let Some(sw) = self.switches.get_mut(node_id) {
            sw.name = name;
            Ok(())
        } else if let Some(r) = self.routers.get_mut(node_id) {
            r.name = name;
            Ok(())
        } else if let Some(fw) = self.firewalls.get_mut(node_id) {
            fw.name = name;
            fw.router.name = fw.name.clone();
            Ok(())
        } else {
            Err(format!("Node {node_id} not found"))
        }
    }

    pub fn connect(
        &mut self,
        cable_id: impl Into<String>,
        end_a: Endpoint,
        end_b: Endpoint,
    ) -> Result<(), String> {
        let cable_id = cable_id.into();
        if self.cables.contains_key(&cable_id) {
            return Err(format!("Cable {cable_id} already exists"));
        }
        let key_a = (end_a.node_id.clone(), end_a.port_id.clone());
        let key_b = (end_b.node_id.clone(), end_b.port_id.clone());
        if self.port_to_cable.contains_key(&key_a) {
            return Err(format!("Port {}:{} is already connected", end_a.node_id, end_a.port_id));
        }
        if self.port_to_cable.contains_key(&key_b) {
            return Err(format!("Port {}:{} is already connected", end_b.node_id, end_b.port_id));
        }

        // Ensure switch ports / router interfaces exist
        self.ensure_port_exists(&end_a);
        self.ensure_port_exists(&end_b);

        let seed = self.alloc_seed();
        let cable = VirtualCable::new(cable_id.clone(), end_a, end_b, seed);
        self.cables.insert(cable_id.clone(), cable);
        self.port_to_cable.insert(key_a, cable_id.clone());
        self.port_to_cable.insert(key_b, cable_id);
        Ok(())
    }

    fn ensure_port_exists(&mut self, ep: &Endpoint) {
        if let Some(sw) = self.switches.get_mut(&ep.node_id) {
            sw.add_port(ep.port_id.clone());
        } else if self.routers.contains_key(&ep.node_id) {
            let needs_iface = self
                .routers
                .get(&ep.node_id)
                .map_or(false, |r| !r.interfaces.contains_key(&ep.port_id));
            if needs_iface {
                let mac = self.alloc_mac();
                if let Some(r) = self.routers.get_mut(&ep.node_id) {
                    r.add_interface(RouterInterface::new(ep.port_id.clone(), mac));
                }
            }
        } else if self.firewalls.contains_key(&ep.node_id) {
            let needs_iface = self
                .firewalls
                .get(&ep.node_id)
                .map_or(false, |fw| !fw.router.interfaces.contains_key(&ep.port_id));
            if needs_iface {
                let mac = self.alloc_mac();
                if let Some(fw) = self.firewalls.get_mut(&ep.node_id) {
                    fw.add_interface(RouterInterface::new(ep.port_id.clone(), mac));
                }
            }
        }
    }

    pub fn disconnect(&mut self, cable_id: &str) {
        if let Some(cable) = self.cables.remove(cable_id) {
            self.port_to_cable
                .remove(&(cable.end_a.node_id.clone(), cable.end_a.port_id.clone()));
            self.port_to_cable
                .remove(&(cable.end_b.node_id.clone(), cable.end_b.port_id.clone()));

            if let Some(sw) = self.switches.get_mut(&cable.end_a.node_id) {
                sw.remove_port(&cable.end_a.port_id);
            }
            if let Some(sw) = self.switches.get_mut(&cable.end_b.node_id) {
                sw.remove_port(&cable.end_b.port_id);
            }
        }
    }

    pub fn update_cable_config(&mut self, cable_id: &str, config: CableConfig) -> Result<(), String> {
        let cable = self
            .cables
            .get_mut(cable_id)
            .ok_or_else(|| format!("Cable {cable_id} not found"))?;
        cable.config = config;
        Ok(())
    }

    pub fn configure_host_ip(
        &mut self,
        host_id: &str,
        ip: Option<Ipv4Addr>,
        prefix_len: u8,
        gateway: Option<Ipv4Addr>,
    ) -> Result<(), String> {
        let host = self
            .hosts
            .get_mut(host_id)
            .ok_or_else(|| format!("Host {host_id} not found"))?;
        host.configure_ip(ip, prefix_len, gateway);
        Ok(())
    }

    pub fn configure_router_interface(
        &mut self,
        router_id: &str,
        iface_id: &str,
        ip: Option<Ipv4Addr>,
        prefix_len: u8,
    ) -> Result<(), String> {
        if !self.routers.contains_key(router_id) {
            return Err(format!("Router {router_id} not found"));
        }
        let needs_iface = self
            .routers
            .get(router_id)
            .map_or(false, |r| !r.interfaces.contains_key(iface_id));
        if needs_iface {
            let mac = self.alloc_mac();
            if let Some(r) = self.routers.get_mut(router_id) {
                r.add_interface(RouterInterface::new(iface_id, mac));
            }
        }
        self.routers
            .get_mut(router_id)
            .unwrap()
            .configure_interface(iface_id, ip, prefix_len)
    }

    pub fn add_router_route(&mut self, router_id: &str, route: RouteEntry) -> Result<(), String> {
        let router = self
            .routers
            .get_mut(router_id)
            .ok_or_else(|| format!("Router {router_id} not found"))?;
        router.add_route(route);
        Ok(())
    }

    pub fn remove_router_route(&mut self, router_id: &str, index: usize) -> Result<(), String> {
        let router = self
            .routers
            .get_mut(router_id)
            .ok_or_else(|| format!("Router {router_id} not found"))?;
        router.remove_route(index);
        Ok(())
    }

    pub fn configure_firewall_interface(
        &mut self,
        fw_id: &str,
        iface_id: &str,
        ip: Option<Ipv4Addr>,
        prefix_len: u8,
    ) -> Result<(), String> {
        if !self.firewalls.contains_key(fw_id) {
            return Err(format!("Firewall {fw_id} not found"));
        }
        let needs_iface = self
            .firewalls
            .get(fw_id)
            .map_or(false, |fw| !fw.router.interfaces.contains_key(iface_id));
        if needs_iface {
            let mac = self.alloc_mac();
            if let Some(fw) = self.firewalls.get_mut(fw_id) {
                fw.add_interface(RouterInterface::new(iface_id, mac));
            }
        }
        self.firewalls
            .get_mut(fw_id)
            .unwrap()
            .configure_interface(iface_id, ip, prefix_len)
    }

    pub fn add_firewall_route(&mut self, fw_id: &str, route: RouteEntry) -> Result<(), String> {
        let fw = self
            .firewalls
            .get_mut(fw_id)
            .ok_or_else(|| format!("Firewall {fw_id} not found"))?;
        fw.add_route(route);
        Ok(())
    }

    pub fn remove_firewall_route(&mut self, fw_id: &str, index: usize) -> Result<(), String> {
        let fw = self
            .firewalls
            .get_mut(fw_id)
            .ok_or_else(|| format!("Firewall {fw_id} not found"))?;
        fw.remove_route(index);
        Ok(())
    }

    pub fn add_firewall_rule(
        &mut self,
        fw_id: &str,
        action: FirewallAction,
        protocol: FirewallProtocol,
        src_cidr: Option<String>,
        dst_cidr: Option<String>,
        dst_port: Option<u16>,
    ) -> Result<u64, String> {
        let fw = self
            .firewalls
            .get_mut(fw_id)
            .ok_or_else(|| format!("Firewall {fw_id} not found"))?;
        Ok(fw.add_rule(action, protocol, src_cidr, dst_cidr, dst_port))
    }

    pub fn remove_firewall_rule(&mut self, fw_id: &str, rule_id: u64) -> Result<(), String> {
        let fw = self
            .firewalls
            .get_mut(fw_id)
            .ok_or_else(|| format!("Firewall {fw_id} not found"))?;
        fw.remove_rule(rule_id);
        Ok(())
    }

    pub fn set_firewall_default_policy(
        &mut self,
        fw_id: &str,
        policy: FirewallAction,
    ) -> Result<(), String> {
        let fw = self
            .firewalls
            .get_mut(fw_id)
            .ok_or_else(|| format!("Firewall {fw_id} not found"))?;
        fw.default_policy = policy;
        Ok(())
    }

    pub fn send_ping(
        &mut self,
        host_id: &str,
        target: Ipv4Addr,
        ident: u16,
        seq: u16,
    ) -> Result<(), String> {
        let now_ms = self.now_ms;
        let host = self
            .hosts
            .get_mut(host_id)
            .ok_or_else(|| format!("Host {host_id} not found"))?;
        host.send_ping(target, ident, seq, now_ms)
    }

    /// Advance the simulation deterministically by `delta_ms` milliseconds in 1ms ticks.
    pub fn step(&mut self, delta_ms: u64) {
        for _ in 0..delta_ms {
            self.tick_one_ms();
            self.now_ms += 1;
        }
    }

    /// Advance the simulation until the next packet hop (cable delivery or host transmission),
    /// up to `max_ms` ticks. Returns `true` if a hop occurred, or `false` if idle.
    pub fn step_hop(&mut self, max_ms: u64) -> bool {
        let has_in_flight = self.cables.values().any(|c| c.in_flight_count() > 0);
        let start_anim_len = self.animation_events.len();
        let start_drop_len = self.dropped_events.len();

        if !has_in_flight {
            self.tick_one_ms();
            self.now_ms += 1;
            return self.animation_events.len() > start_anim_len
                || self.dropped_events.len() > start_drop_len;
        }

        let mut advanced = 0;
        while advanced < max_ms {
            let had_due = self
                .cables
                .values()
                .any(|c| c.next_delivery_ms().map_or(false, |t| t <= self.now_ms));
            self.tick_one_ms();
            self.now_ms += 1;
            advanced += 1;
            if self.animation_events.len() > start_anim_len
                || self.dropped_events.len() > start_drop_len
                || had_due
            {
                return true;
            }
        }
        false
    }

    fn tick_one_ms(&mut self) {
        let now_ms = self.now_ms;

        // 1. Collect all due frames from all cables
        let mut deliveries: Vec<(Endpoint, Vec<u8>)> = Vec::new();
        for cable in self.cables.values_mut() {
            deliveries.extend(cable.pop_due(now_ms));
        }

        // 2. Deliver frames to hosts, switches, and routers
        let mut outbound: Vec<(Endpoint, Vec<u8>)> = Vec::new();

        for (target, frame) in deliveries {
            if let Some(host) = self.hosts.get_mut(&target.node_id) {
                host.device.push_rx(frame);
            } else if let Some(sw) = self.switches.get_mut(&target.node_id) {
                let forwarded = sw.process_frame(&target.port_id, frame, now_ms);
                for (out_port, out_frame) in forwarded {
                    outbound.push((Endpoint::new(target.node_id.clone(), out_port), out_frame));
                }
            } else if let Some(router) = self.routers.get_mut(&target.node_id) {
                let forwarded = router.process_frame(&target.port_id, frame, now_ms);
                for (out_iface, out_frame) in forwarded {
                    outbound.push((Endpoint::new(target.node_id.clone(), out_iface), out_frame));
                }
            } else if let Some(fw) = self.firewalls.get_mut(&target.node_id) {
                let forwarded = fw.process_frame(&target.port_id, frame, now_ms);
                for (out_iface, out_frame) in forwarded {
                    outbound.push((Endpoint::new(target.node_id.clone(), out_iface), out_frame));
                }
            }
        }

        // 3. Poll all hosts and drain their TX queues
        for (host_id, host) in self.hosts.iter_mut() {
            host.poll(now_ms);
            while let Some(frame) = host.device.pop_tx() {
                outbound.push((Endpoint::new(host_id.clone(), "eth0"), frame));
            }
        }

        // 4. Inject all outbound frames into their connected cables
        for (from_ep, frame) in outbound {
            let key = (from_ep.node_id.clone(), from_ep.port_id.clone());
            if let Some(cable_id) = self.port_to_cable.get(&key) {
                if let Some(cable) = self.cables.get_mut(cable_id) {
                    let size = frame.len();
                    let protocol = classify_frame_protocol(&frame);
                    let to_ep = if cable.end_a.node_id == from_ep.node_id
                        && cable.end_a.port_id == from_ep.port_id
                    {
                        cable.end_b.clone()
                    } else {
                        cable.end_a.clone()
                    };
                    self.packet_tap.record(
                        now_ms,
                        cable_id.clone(),
                        from_ep.node_id.clone(),
                        from_ep.port_id.clone(),
                        to_ep.node_id.clone(),
                        to_ep.port_id,
                        &frame,
                    );
                    if let Some((direction, deliver_at_ms)) =
                        cable.transmit(&from_ep.node_id, &from_ep.port_id, frame, now_ms)
                    {
                        self.animation_events.push(EdgeAnimationEvent {
                            cable_id: cable_id.clone(),
                            direction,
                            start_ms: now_ms,
                            deliver_at_ms,
                            protocol,
                            size,
                        });
                    } else {
                        let reason = if !cable.config.up {
                            "Link is DOWN".to_string()
                        } else {
                            format!("Packet loss ({}%)", cable.config.loss_percent)
                        };
                        self.dropped_events.push(DroppedPacketEvent {
                            cable_id: cable_id.clone(),
                            from_node: from_ep.node_id.clone(),
                            to_node: to_ep.node_id.clone(),
                            protocol,
                            reason,
                            timestamp_ms: now_ms,
                        });
                    }
                }
            }
        }
    }

    pub fn drain_animation_events(&mut self) -> Vec<EdgeAnimationEvent> {
        std::mem::take(&mut self.animation_events)
    }

    pub fn drain_dropped_events(&mut self) -> Vec<DroppedPacketEvent> {
        std::mem::take(&mut self.dropped_events)
    }

    pub fn drain_packets(&mut self) -> Vec<CapturedPacket> {
        self.packet_tap.drain_batch()
    }

    pub fn export_pcap(&self) -> Vec<u8> {
        self.packet_tap.export_pcap()
    }

    pub fn clear_packets(&mut self) {
        self.packet_tap.clear();
    }

    pub fn attach_plugin(&mut self, host_id: &str, plugin_id: &str) -> Result<(), String> {
        let plugin = self.plugin_registry.create(plugin_id)?;
        let now_ms = self.now_ms;
        let host = self
            .hosts
            .get_mut(host_id)
            .ok_or_else(|| format!("Host {host_id} not found"))?;
        host.attach_plugin(plugin, now_ms);
        Ok(())
    }

    pub fn detach_plugin(&mut self, host_id: &str, plugin_id: &str) -> Result<(), String> {
        let now_ms = self.now_ms;
        let host = self
            .hosts
            .get_mut(host_id)
            .ok_or_else(|| format!("Host {host_id} not found"))?;
        host.detach_plugin(plugin_id, now_ms);
        Ok(())
    }

    pub fn run_plugin_command(
        &mut self,
        host_id: &str,
        plugin_id: &str,
        cmd: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let now_ms = self.now_ms;
        let host = self
            .hosts
            .get_mut(host_id)
            .ok_or_else(|| format!("Host {host_id} not found"))?;
        host.run_plugin_command(plugin_id, cmd, now_ms)
    }

    pub fn set_host_dns(&mut self, host_id: &str, dns_ip: Option<Ipv4Addr>) -> Result<(), String> {
        let host = self
            .hosts
            .get_mut(host_id)
            .ok_or_else(|| format!("Host {host_id} not found"))?;
        host.dns_servers.clear();
        if let Some(ip) = dns_ip {
            host.dns_servers.push(ip);
        }
        Ok(())
    }

    pub fn exec_console_command(&mut self, host_id: &str, line: &str) -> Result<String, String> {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.is_empty() {
            return Ok(String::new());
        }
        let now_ms = self.now_ms;
        match parts[0] {
            "help" => Ok("Commands: ip addr | arp -a | ping <ip|host> | dig <host> | curl <url> | ls | cat <file>".into()),
            "ip" if parts.get(1) == Some(&"addr") => {
                let host = self.hosts.get(host_id).ok_or("Host not found")?;
                let ip_str = host
                    .ip_cidr
                    .map(|(ip, p)| format!("{ip}/{p}"))
                    .unwrap_or_else(|| "unassigned".into());
                let gw_str = host
                    .gateway
                    .map(|g| g.to_string())
                    .unwrap_or_else(|| "none".into());
                let dns_str = if host.dns_servers.is_empty() {
                    "none".into()
                } else {
                    host.dns_servers
                        .iter()
                        .map(|d| d.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                Ok(format!(
                    "eth0: mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\n  inet {ip_str}\n  gateway {gw_str}\n  dns {dns_str}",
                    host.mac[0], host.mac[1], host.mac[2], host.mac[3], host.mac[4], host.mac[5]
                ))
            }
            "arp" => {
                let host = self.hosts.get(host_id).ok_or("Host not found")?;
                let mut lines = Vec::new();
                for (host_name, ip) in &host.dns_cache {
                    lines.push(format!("dns-cache: {host_name} -> {ip}"));
                }
                if lines.is_empty() {
                    Ok("ARP/Neighbor table managed by smoltcp (see Packet Inspector for ARP frames).".into())
                } else {
                    Ok(lines.join("\n"))
                }
            }
            "ls" => {
                let host = self.hosts.get(host_id).ok_or("Host not found")?;
                if host.files.is_empty() {
                    Ok("(empty)".into())
                } else {
                    Ok(host.files.keys().cloned().collect::<Vec<_>>().join("\n"))
                }
            }
            "cat" => {
                let name = parts.get(1).ok_or("Usage: cat <filename>")?;
                let host = self.hosts.get(host_id).ok_or("Host not found")?;
                host.files
                    .get(*name)
                    .cloned()
                    .ok_or_else(|| format!("File not found: {name}"))
            }
            "ping" => {
                let target_str = parts.get(1).ok_or("Usage: ping <ip|hostname>")?;
                let target_ip: Ipv4Addr = if let Ok(ip) = target_str.parse() {
                    ip
                } else {
                    let host = self.hosts.get(host_id).ok_or("Host not found")?;
                    *host
                        .dns_cache
                        .get(&target_str.to_lowercase())
                        .ok_or_else(|| format!("Unknown host '{target_str}'. Run 'dig {target_str}' first."))?
                };
                self.send_ping(host_id, target_ip, 0x1234, 1)?;
                Ok(format!("PING {target_ip} sent (watch simulation / replies)"))
            }
            "dig" => {
                let hostname = parts.get(1).ok_or("Usage: dig <hostname>")?;
                self.attach_plugin(host_id, "dns-resolver")?;
                self.run_plugin_command(
                    host_id,
                    "dns-resolver",
                    serde_json::json!({ "command": "lookup", "hostname": hostname }),
                )?;
                Ok(format!("DNS A query sent for {hostname}"))
            }
            "curl" => {
                let url = parts.get(1).ok_or("Usage: curl <http://...> ")?;
                self.attach_plugin(host_id, "http-client")?;
                self.run_plugin_command(
                    host_id,
                    "http-client",
                    serde_json::json!({ "command": "request", "method": "GET", "url": url }),
                )?;
                Ok(format!("HTTP GET {url} initiated"))
            }
            other => {
                let _ = now_ms;
                Err(format!("Unknown command '{other}'. Type 'help'."))
            }
        }
    }
}

fn classify_frame_protocol(frame: &[u8]) -> String {
    if frame.len() < 14 {
        return "ETH".to_string();
    }
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    match ethertype {
        0x0806 => "ARP".to_string(),
        0x0800 => {
            if frame.len() >= 24 {
                match frame[23] {
                    1 => "ICMP".to_string(),
                    6 => "TCP".to_string(),
                    17 => "UDP".to_string(),
                    _ => "IPv4".to_string(),
                }
            } else {
                "IPv4".to_string()
            }
        }
        0x86DD => "IPv6".to_string(),
        _ => "ETH".to_string(),
    }
}
