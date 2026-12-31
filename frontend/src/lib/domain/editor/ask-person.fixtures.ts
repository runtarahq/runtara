import type { ExecutionPlan } from '#lib/api/types.js';

export const ASK_PERSON_PLANS: Record<string, { workflowId: string; plan: ExecutionPlan }> = {
	'Split shipments when stock is short': {
		workflowId: 'wf_split',
		plan: {
			entryPoint: 'step-1',
			inputSchema: {
				order_id: { type: 'string', label: 'Order', default: '#1042' },
				customer: { type: 'string', label: 'Customer', default: 'Jana Weber, Leipzig' },
				in_stock: { type: 'string', label: 'In stock', default: 'Lamp, 2 brackets' },
				back_friday: { type: 'string', label: 'Back Friday', default: 'Oak shelf' },
				extra_shipping: { type: 'number', label: 'Extra shipping', default: 6.9 }
			},
			steps: {
				'step-1': {
					id: 'step-1',
					name: 'Read open shipment',
					stepType: 'Table',
					tableId: 'tb_shipments',
					action: 'query',
					inputMapping: {
						order_id: { type: 'reference', stepId: '__input', path: 'order_id' }
					},
					next: 'step-helper'
				},
				'step-helper': {
					id: 'step-helper',
					name: 'Current timestamp',
					stepType: 'CurrentTimestamp',
					next: 'step-ask-split'
				},
				'step-ask-split': {
					id: 'step-ask-split',
					name: 'Ask a person',
					stepType: 'WaitForSignal',
					actionKey: 'ask_split',
					mode: 'choice',
					label: 'Ship order [Order] in two parts?',
					message:
						'One item is out of stock until Friday. The workflow asks before splitting a shipment because it costs extra.',
					context: {
						Order: { type: 'reference', stepId: '__input', path: 'order_id' },
						Customer: { type: 'reference', stepId: '__input', path: 'customer' },
						'In stock': { type: 'reference', stepId: '__input', path: 'in_stock' },
						'Back Friday': { type: 'reference', stepId: '__input', path: 'back_friday' },
						'Extra shipping': { type: 'reference', stepId: '__input', path: 'extra_shipping' }
					},
					responseSchema: {
						decision: {
							type: 'string',
							required: true,
							enum: ['split', 'wait'],
							enumOptions: [
								{
									value: 'split',
									label: 'Split it',
									description: 'Lamp and brackets ship today. The shelf ships Friday. €6.90 extra.'
								},
								{
									value: 'wait',
									label: 'Wait for Friday',
									description: 'The whole order ships Friday. The customer gets an email saying so.'
								}
							],
							default: 'split'
						}
					},
					assignee: { kind: 'person', personId: 'u_me', name: 'Lena Fischer' },
					timeoutMs: 21 * 3_600_000,
					onTimeout: 'remind',
					onWait: 'step-notify-warehouse',
					next: 'step-route'
				},
				'step-notify-warehouse': {
					id: 'step-notify-warehouse',
					name: 'Post in #fulfilment',
					stepType: 'Slack',
					connectionId: 'c_slack',
					action: 'post_message',
					inputMapping: {
						channel: { type: 'immediate', value: '#fulfilment' },
						text: { type: 'immediate', value: 'Waiting on split decision' }
					}
				},
				'step-route': {
					id: 'step-route',
					name: 'Route by answer',
					stepType: 'Switch',
					cases: [
						{ value: 'split', label: 'Split it', next: 'step-dhl-split' },
						{ value: 'wait', label: 'Wait for Friday', next: 'step-email-wait' }
					],
					defaultCase: 'finish-done'
				},
				'step-dhl-split': {
					id: 'step-dhl-split',
					name: 'Create split DHL label',
					stepType: 'Http',
					connectionId: 'c_dhl',
					action: 'create_shipment',
					next: 'finish-done'
				},
				'step-email-wait': {
					id: 'step-email-wait',
					name: 'Email customer about Friday',
					stepType: 'Gmail',
					connectionId: 'c_gmail',
					action: 'send_email',
					next: 'finish-done'
				},
				'finish-done': {
					id: 'finish-done',
					name: 'Done',
					stepType: 'Finish',
					outputs: {
						decision: { type: 'reference', stepId: 'step-ask-split', path: 'decision' }
					}
				}
			}
		}
	},
	'Pay approved vendor bills': {
		workflowId: 'wf_pay_bill',
		plan: {
			entryPoint: 'step-1',
			inputSchema: {
				supplier: { type: 'string', label: 'Supplier', default: 'Nordlicht Leuchten GmbH' },
				bill: { type: 'string', label: 'Bill', default: 'NL-2026-1187' },
				amount: { type: 'number', label: 'Amount', default: 4820 },
				purchase_order: { type: 'string', label: 'Purchase order', default: 'None found' }
			},
			steps: {
				'step-1': {
					id: 'step-1',
					name: 'Match bill to purchase order',
					stepType: 'Table',
					tableId: 'tb_bills',
					action: 'query',
					next: 'step-ask-pay-bill'
				},
				'step-ask-pay-bill': {
					id: 'step-ask-pay-bill',
					name: 'Ask a person',
					stepType: 'WaitForSignal',
					actionKey: 'ask_pay_bill',
					mode: 'choice',
					label: "Pay [Supplier]'s bill of [Amount]?",
					message: 'Bills over €2,500 are paid only after someone in Finance agrees.',
					context: {
						Supplier: { type: 'reference', stepId: '__input', path: 'supplier' },
						Bill: { type: 'reference', stepId: '__input', path: 'bill' },
						Amount: { type: 'reference', stepId: '__input', path: 'amount' },
						Due: { type: 'immediate', value: 'in 6 days' },
						'Purchase order': { type: 'reference', stepId: '__input', path: 'purchase_order' }
					},
					responseSchema: {
						decision: {
							type: 'string',
							required: true,
							enum: ['pay', 'hold', 'reject'],
							enumOptions: [
								{
									value: 'pay',
									label: 'Pay it',
									description: 'The bill is paid on its due date and booked to the ledger.'
								},
								{
									value: 'hold',
									label: 'Hold and ask Nordlicht',
									description:
										'The bill is not paid. Nordlicht gets an email asking for the purchase order number.'
								},
								{
									value: 'reject',
									label: 'Reject it',
									description: 'The bill is marked rejected and not paid. Nordlicht is told why.'
								}
							],
							default: 'hold'
						}
					},
					warning: {
						fact: 'Purchase order',
						op: 'eq',
						value: 'None found',
						text: 'No purchase order matches this bill. The last bill from Nordlicht was €2,150.'
					},
					assignee: { kind: 'person', personId: 'u_me', name: 'Lena Fischer' },
					timeoutMs: 48 * 3_600_000,
					onTimeout: 'remind',
					next: 'step-route'
				},
				'step-route': {
					id: 'step-route',
					name: 'Route by answer',
					stepType: 'Switch',
					cases: [
						{ value: 'pay', label: 'Pay it', next: 'step-bank-pay' },
						{ value: 'hold', label: 'Hold and ask Nordlicht', next: 'step-email-hold' },
						{ value: 'reject', label: 'Reject it', next: 'step-err-reject' }
					],
					defaultCase: 'finish-done'
				},
				'step-bank-pay': {
					id: 'step-bank-pay',
					name: 'Schedule Commerzbank transfer',
					stepType: 'Http',
					connectionId: 'c_bank',
					action: 'transfer',
					next: 'finish-done'
				},
				'step-email-hold': {
					id: 'step-email-hold',
					name: 'Ask vendor for PO number',
					stepType: 'Gmail',
					connectionId: 'c_gmail',
					action: 'send_email',
					next: 'finish-done'
				},
				'step-err-reject': {
					id: 'step-err-reject',
					name: 'Reject unapproved bill',
					stepType: 'Error',
					errorCode: 'BUDGET_REJECTED',
					errorMessage: 'Bill was rejected during approval.',
					errorKind: 'permanent'
				},
				'finish-done': { id: 'finish-done', name: 'Done', stepType: 'Finish' }
			}
		}
	},
	'Approve partner discounts': {
		workflowId: 'wf_discount',
		plan: {
			entryPoint: 'step-1',
			steps: {
				'step-1': {
					id: 'step-1',
					name: 'Fetch partner renewal',
					stepType: 'Http',
					connectionId: 'c_salesforce',
					action: 'get_deal',
					next: 'step-ask-discount'
				},
				'step-ask-discount': {
					id: 'step-ask-discount',
					name: 'Ask a person',
					stepType: 'WaitForSignal',
					actionKey: 'ask_discount',
					mode: 'choice',
					label: 'Give [Partner] a [Asked for] discount on their renewal?',
					message: 'Discounts above 10% need a team lead. Brightwave sold 41 licences this year.',
					context: {
						Partner: { type: 'immediate', value: 'Brightwave Solutions' },
						Renewal: { type: 'immediate', value: '€38,400 a year' },
						'Asked for': { type: 'immediate', value: '15%' },
						Usual: { type: 'immediate', value: '10%' }
					},
					responseSchema: {
						decision: {
							type: 'string',
							required: true,
							enum: ['fifteen', 'ten'],
							enumOptions: [
								{
									value: 'fifteen',
									label: 'Give 15%',
									description: 'The renewal quote goes out today at €32,640.'
								},
								{
									value: 'ten',
									label: 'Offer 10%',
									description: 'The renewal quote goes out today at €34,560, with a note from you.'
								}
							],
							default: 'ten'
						}
					},
					assignee: { kind: 'team', teamId: 't_ops', teamName: 'Operations leads' },
					timeoutMs: 40 * 3_600_000,
					onTimeout: 'remind',
					next: 'step-route'
				},
				'step-route': {
					id: 'step-route',
					name: 'Route by answer',
					stepType: 'Switch',
					cases: [
						{ value: 'fifteen', label: 'Give 15%', next: 'step-send-quote' },
						{ value: 'ten', label: 'Offer 10%', next: 'step-send-quote' }
					],
					defaultCase: 'finish-done'
				},
				'step-send-quote': {
					id: 'step-send-quote',
					name: 'Update renewal quote',
					stepType: 'Http',
					connectionId: 'c_salesforce',
					action: 'update_quote',
					next: 'finish-done'
				},
				'finish-done': { id: 'finish-done', name: 'Done', stepType: 'Finish' }
			}
		}
	},
	'Approve return requests': {
		workflowId: 'wf_return',
		plan: {
			entryPoint: 'step-1',
			steps: {
				'step-1': {
					id: 'step-1',
					name: 'Read return request',
					stepType: 'Table',
					tableId: 'tb_returns',
					action: 'query',
					next: 'step-ask-return'
				},
				'step-ask-return': {
					id: 'step-ask-return',
					name: 'Ask a person',
					stepType: 'WaitForSignal',
					actionKey: 'ask_return',
					mode: 'choice',
					label: 'Accept the return of order 1077?',
					message: '',
					context: {
						return_reason: { type: 'immediate', value: 'Arrived after the event' },
						refund_amount: { type: 'immediate', value: '€89.00' },
						days_since_delivery: { type: 'immediate', value: '41' }
					},
					responseSchema: {
						decision: {
							type: 'string',
							required: true,
							enum: ['approve', 'reject']
						}
					},
					assignee: null,
					timeoutMs: 72 * 3_600_000,
					onTimeout: 'fail',
					next: 'finish-done'
				},
				'finish-done': { id: 'finish-done', name: 'Done', stepType: 'Finish' }
			}
		}
	}
};
