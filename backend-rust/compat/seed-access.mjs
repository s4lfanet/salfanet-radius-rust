// Rows for `crates/domain/src/rbac.rs` and the e-voucher / public stats routes: several permission categories, an inactive
// permission, role templates inserted out of id order, plans with different prices and flags, and enough active customers and
// vouchers for the round-down-to-ten to matter. Called by generate.mjs after seedRequests.

export async function seedAccess(prisma) {
  const at = (day) => new Date(Date.UTC(2026, 1, day, 6, 7, 8, 910));
  const perm = (key, category, extra = {}) => ({ id: `pa_${key}`, key, name: `Nama ${key}`, category, createdAt: at(1), updatedAt: at(2), ...extra });
  await prisma.permission.createMany({
    data: [
      perm('zeta.view', 'NETWORK', { description: 'Lihat “jaringan” ✓' }),
      perm('alpha.view', 'INVOICES'),
      perm('alpha.edit', 'INVOICES', { description: 'Ubah' }),
      perm('beta.view', 'INVOICES', { isActive: false }),
      perm('mid.view', 'Users'),
      perm('last.view', 'ZZ_LAST'),
    ],
  });
  // Ids that sort against the permission ids, so a template's order shows which index the database reads it by.
  await prisma.rolePermission.createMany({
    data: [
      ['rp_1', 'COLLECTOR', 'zeta.view'], ['rp_9', 'COLLECTOR', 'alpha.view'], ['rp_5', 'COLLECTOR', 'beta.view'], ['rp_3', 'COLLECTOR', 'mid.view'],
      ['rp_7', 'MARKETING', 'last.view'],
    ].map(([id, role, key]) => ({ id, role, permissionId: `pa_${key}` })),
  });

  // Collectors for /api/collector/list: one with an area and routers (one of them gone), one without a scope, one inactive.
  await prisma.adminUser.createMany({
    data: [
      { id: 'col_scope', username: 'col_scope', password: 'unused', name: 'Zulkifli “✓”', email: 'z@example.invalid', phone: '62811', role: 'COLLECTOR', areaId: 'area_b', collectorRouterIds: ['nas_2', 'nas_ghost', 'nas_1', '', 4], lastLogin: at(9), createdAt: at(4), updatedAt: at(5) },
      { id: 'col_plain', username: 'col_plain', password: 'unused', name: 'alpha', role: 'COLLECTOR', createdAt: at(3), updatedAt: at(3) },
      { id: 'col_off', username: 'col_off', password: 'unused', name: 'Budi', role: 'COLLECTOR', isActive: false, createdAt: at(2), updatedAt: at(2) },
    ],
  });

  const plan = { costPrice: 1000, speed: '2M/2M', validityValue: 1, validityUnit: 'DAYS' };
  await prisma.hotspotProfile.createMany({
    data: [
      { ...plan, id: 'ev_cheap', name: 'Murah ✓', sellingPrice: 1500, createdAt: at(3), updatedAt: at(3) },
      { ...plan, id: 'ev_dear', name: 'Mahal', sellingPrice: 45000, validityValue: 30, validityUnit: 'DAYS', createdAt: at(4), updatedAt: at(4) },
      { ...plan, id: 'ev_off', name: 'Tanpa e-voucher', sellingPrice: 500, eVoucherAccess: false, createdAt: at(5), updatedAt: at(5) },
      { ...plan, id: 'ev_inactive', name: 'Nonaktif', sellingPrice: 700, isActive: false, createdAt: at(6), updatedAt: at(6) },
    ],
  });

  const users = Array.from({ length: 18 }, (_, i) => ({ id: `st_${i}`, username: `stat${i}`, password: 'x', name: `Stat ${i}`, phone: `62850000${String(i).padStart(4, '0')}`, createdAt: at(7), updatedAt: at(7) }));
  await prisma.pppoeUser.createMany({ data: users });
  const vouchers = Array.from({ length: 27 }, (_, i) => ({ id: `sv_${i}`, code: `STAT${i}`, profileId: 'ev_cheap', status: i < 25 ? 'ACTIVE' : 'WAITING', createdAt: at(8), updatedAt: at(8) }));
  await prisma.hotspotVoucher.createMany({ data: vouchers });

  // Incidents in every state, newest first by createdAt (no ties: the legacy query has no tie-break).
  const when = (hour) => new Date(Date.UTC(2026, 1, 9, hour, 11, 12, 345));
  const incident = (id, status, hour, extra = {}) => ({
    id, nodeType: 'odp', nodeId: `odp_${id}`, nodeName: `ODP ${id} “✓”`, title: `Gangguan ${id}`, status, downCount: hour, totalCount: 30,
    createdAt: when(hour), updatedAt: when(hour + 1), ...extra,
  });
  await prisma.networkIncident.createMany({
    data: [
      incident('i_open', 'open', 1, { affectedAreaIds: ['area_a', 'area_b'] }),
      incident('i_ack', 'acknowledged', 2, { assigneeId: 'super', assigneeName: 'Nama super', acknowledgedAt: when(3), affectedAreaIds: [] }),
      incident('i_route', 'en_route', 4, { escalatedAt: when(5), affectedAreaIds: { not: 'a list' } }),
      incident('i_site', 'on_site', 6, { ttrRemindedAt: when(7) }),
      incident('i_done', 'resolved', 8, { resolvedAt: when(9), resolvedBy: 'super', autoResolved: true, affectedAreaIds: ['area_c'] }),
      incident('i_done2', 'resolved', 10, { resolvedAt: when(11) }),
    ],
  });

  await prisma.backupHistory.createMany({
    data: [
      { id: 'bk_1', filename: 'db-1.sql.gz', filepath: '/var/backups/db-1.sql.gz', filesize: 5368709120n, type: 'auto', status: 'success', createdAt: when(1) },
      { id: 'bk_2', filename: 'db-2.sql.gz', filepath: null, filesize: 0n, type: 'manual', status: 'failed', method: 'telegram', error: 'Gagal “kirim” ✓\nbaris dua', createdAt: when(2) },
      { id: 'bk_3', filename: 'db-3.sql.gz', filesize: 1234n, type: 'manual', status: 'success', method: 'both', createdAt: when(3) },
    ],
  });

  // Staff lists: technicians of both account kinds (one without a phone, one inactive), sorted by name.
  const staff = (id, role, name, extra = {}) => ({ id, username: id, password: 'unused', name, role, ...extra });
  await prisma.adminUser.createMany({
    data: [
      staff('tech_z', 'TECHNICIAN', 'Zaki Teknisi ✓', { phone: '0812000111' }),
      staff('tech_a', 'TECHNICIAN', 'Adi Teknisi'),
      staff('tech_off', 'TECHNICIAN', 'Mati Teknisi', { isActive: false, phone: '0812000222' }),
      staff('col_zz', 'COLLECTOR', 'Zulkifli Kolektor', { phone: '0812000333' }),
      staff('col_aa', 'COLLECTOR', 'Ahmad Kolektor “satu”'),
    ],
  });
  await prisma.technician.createMany({
    data: [
      { id: 'ft_b', name: 'Budi Lapangan', phoneNumber: '0813000001', createdAt: at(9), updatedAt: at(9) },
      { id: 'ft_a', name: 'Andi Lapangan', phoneNumber: '0813000002', createdAt: at(9), updatedAt: at(9) },
      { id: 'ft_off', name: 'Cabut Lapangan', phoneNumber: '0813000003', isActive: false, createdAt: at(9), updatedAt: at(9) },
    ],
  });
}
