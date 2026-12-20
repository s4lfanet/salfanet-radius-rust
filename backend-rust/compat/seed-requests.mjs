// Rows for the lists in `crates/domain/src/requests.rs`: payment proofs from collectors, suspension requests and
// collectors with different work areas. Called by generate.mjs after the catalog rows exist.

export async function seedRequests(prisma) {
  const at = (day, hour = 3) => new Date(Date.UTC(2026, 0, day, hour, 4, 5, 678));
  const invoices = await prisma.invoice.findMany({ orderBy: { id: 'asc' }, take: 3, select: { id: true, userId: true } });
  if (invoices.length < 3) throw new Error('seedRequests needs three invoices');
  const [one, two, three] = invoices;
  // An empty customer name falls through to the user's name, then to the proof's username.
  await prisma.invoice.update({ where: { id: two.id }, data: { customerName: '' } });
  await prisma.invoice.update({ where: { id: three.id }, data: { customerName: 'Nama “Invoice” ✓' } });

  await prisma.adminUser.createMany({
    data: [
      { id: 'col_area_routers', username: 'col_area_routers', password: 'unused', name: 'Budi', role: 'COLLECTOR', areaId: 'area_b', collectorRouterIds: ['nas_1', 'nas_2'] },
      { id: 'col_area', username: 'col_area', password: 'unused', name: 'Andi', role: 'COLLECTOR', areaId: 'area_c' },
      { id: 'col_routers', username: 'col_routers', password: 'unused', name: 'Zed', role: 'COLLECTOR', collectorRouterIds: ['nas_1', '', 7, null, 'nas_2'] },
      { id: 'col_none', username: 'col_none_login', password: 'unused', name: '', role: 'COLLECTOR', collectorRouterIds: [] },
      { id: 'col_off', username: 'col_off', password: 'unused', name: 'Nonaktif', role: 'COLLECTOR', isActive: false },
      { id: 'col_bad_json', username: 'col_bad_json', password: 'unused', name: 'Json aneh', role: 'COLLECTOR', collectorRouterIds: { not: 'a list' } },
    ],
  });

  const proof = (id, day, extra) => ({
    id, invoiceId: one.id, username: 'user1', amount: 100000, proofImage: 'data:image/png;base64,AAAA', status: 'pending', createdAt: at(day), ...extra,
  });
  await prisma.paymentProof.createMany({
    data: [
      proof('pf_1', 1, { collectorId: 'collector' }),
      proof('pf_2', 2, { invoiceId: 'invoice_that_does_not_exist', username: 'ghost', collectorId: null, proofImage: null }),
      proof('pf_3', 3, { invoiceId: two.id, username: 'fallback-name', collectorId: 'col_area' }),
      proof('pf_4', 4, { invoiceId: three.id, status: 'approved', reviewedAt: at(5), reviewedById: 'super', collectorId: 'collector' }),
      proof('pf_5', 6, { status: 'rejected', rejectReason: 'Buram “tidak jelas” ✓', reviewedAt: at(7), collectorId: 'no_such_collector' }),
      proof('pf_6', 8, { status: 'weird', collectorId: null }),
    ],
  });

  const suspend = (id, userId, status, day, extra) => ({
    id, userId, status, startDate: at(day), endDate: at(day + 3), requestedAt: at(day), updatedAt: at(day), ...extra,
  });
  await prisma.suspendRequest.createMany({
    data: [
      suspend('sr_1', one.userId ?? 'cust_1', 'PENDING', 10, { reason: 'Mudik “Lebaran” ✓' }),
      suspend('sr_2', 'cust_2', 'PENDING', 12, {}),
      suspend('sr_3', 'cust_1', 'APPROVED', 14, { approvedAt: at(15), approvedBy: 'super', adminNotes: 'ok\nbaris 2' }),
      suspend('sr_4', 'cust_3', 'REJECTED', 16, { adminNotes: 'ditolak' }),
      suspend('sr_5', 'cust_2', 'CANCELLED', 18, {}),
    ],
  });
}
