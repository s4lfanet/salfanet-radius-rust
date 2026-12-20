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
  // Ids that sort against the order of insertion, so the order of a template is the id order, as in the legacy query.
  await prisma.rolePermission.createMany({
    data: [
      ['rp_9', 'COLLECTOR', 'zeta.view'], ['rp_1', 'COLLECTOR', 'alpha.view'], ['rp_5', 'COLLECTOR', 'beta.view'], ['rp_3', 'COLLECTOR', 'mid.view'],
      ['rp_7', 'MARKETING', 'last.view'],
    ].map(([id, role, key]) => ({ id, role, permissionId: `pa_${key}` })),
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
}
